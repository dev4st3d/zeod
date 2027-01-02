; Structural CMake captures (gpui-component's TextProvider does not expose node
; text slices reliably for #match?/#any-of? predicates, so keep rules AST-based).
(normal_command (identifier) @function)

[
  (if) (elseif) (else) (endif)
  (foreach) (endforeach) (while) (endwhile)
  (function) (endfunction) (macro) (endmacro)
  (block) (endblock)
] @keyword

(function_command
  (function)
  (argument_list . (argument) @function))

(macro_command
  (macro)
  (argument_list . (argument) @function))

[(line_comment) (bracket_comment)] @comment
[(quoted_argument) (bracket_argument)] @string
(escape_sequence) @string.escape

; Barriers prevent gpui-component's highlighter from merging consecutive
; identical captures across uncaptured text (e.g. "${A} text ${B}" or "a" x "b").
(unquoted_argument) @variable
(variable_ref) @none

(variable) @property
["$" "{" "}" "ENV" "CACHE"] @punctuation.special
["(" ")"] @punctuation.bracket
