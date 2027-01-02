; Common C-family captures absent from tree-sitter-cpp's supplemental query.
; Appended after tree-sitter-cpp's highlights so C++-specific method/template
; captures take precedence over the fallback rules below.
[
  "#include" "#define" "#if" "#ifdef" "#ifndef" "#elif" "#else" "#endif"
  (preproc_directive)
] @preproc

[
  "alignas" "alignof" "break" "case" "const" "continue" "decltype" "default"
  "do" "else" "enum" "extern" "for" "goto" "if" "inline" "operator" "register"
  "return" "sizeof" "static" "static_assert" "struct" "switch" "thread_local"
  "typedef" "union" "volatile" "while"
] @keyword

[
  (primitive_type)
  (sized_type_specifier)
  (type_identifier)
] @type

[
  (string_literal)
  (string_content)
  (char_literal)
  (system_lib_string)
] @string
(escape_sequence) @string.escape
(number_literal) @number
[(true) (false)] @boolean
(null) @constant
(comment) @comment

(function_declarator declarator: (identifier) @function)
(destructor_name (identifier) @function)
(call_expression function: (identifier) @function)
(call_expression function: (field_expression field: (field_identifier) @function))
(preproc_function_def name: (identifier) @function)
(preproc_def name: (identifier) @constant)
(statement_identifier) @label

[
  "=" "==" "!=" "+" "-" "*" "/" "%" "+=" "-=" "*=" "/=" "%=" "++" "--"
  "<" ">" "<=" ">=" "<=>" "&&" "||" "!" "&" "|" "^" "~" "<<" ">>"
  "&=" "|=" "^=" "<<=" ">>=" "->" "->*" ".*" "?"
] @operator

; Punctuation and identifier barriers prevent gpui-component's highlighter from
; merging consecutive identical captures across uncaptured intervening tokens.
["(" ")" "[" "]" "{" "}"] @punctuation.bracket
["," ";" "." "::" ":"] @punctuation.delimiter
(field_identifier) @property
(identifier) @variable
(namespace_identifier) @variable
