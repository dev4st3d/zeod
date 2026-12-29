//! CUDA C++ highlighting over the C++ tree already shipped with Zeod.
//! CUDA-only syntax is colored, not semantically validated.

use std::borrow::Cow;
use std::ops::Range;

use gpui::HighlightStyle;
use gpui_component::highlighter::{HighlightTheme, LanguageRegistry};
use gpui_component::input::{Rope, RopeExt};
use tree_sitter::{InputEdit, Node, Parser, Tree};

pub(super) struct CudaHighlights {
    parser: Parser,
    tree: Option<Tree>,
    text: Rope,
}

impl CudaHighlights {
    pub(super) fn new(text: &Rope) -> Option<Self> {
        let config = LanguageRegistry::singleton().language("cpp")?;
        let mut parser = Parser::new();
        parser.set_language(&config.language).ok()?;
        let mut highlights = Self {
            parser,
            tree: None,
            text: Rope::new(),
        };
        highlights.reparse(text);
        Some(highlights)
    }

    pub(super) fn reparse(&mut self, text: &Rope) {
        if let Some(tree) = &mut self.tree {
            let Some(edit) = rope_edit(&self.text, text) else {
                return;
            };
            tree.edit(&edit);
        }
        self.tree = self.parser.parse_with_options(
            &mut |offset, _| {
                if offset >= text.len() {
                    return &[][..];
                }
                let (chunk, start) = text.chunk(offset);
                &chunk.as_bytes()[offset - start..]
            },
            self.tree.as_ref(),
            None,
        );
        self.text = text.clone();
    }

    pub(super) fn styles(
        &self,
        mut range: Range<usize>,
        theme: &HighlightTheme,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        while range.start < range.end && !is_boundary(&self.text, range.start) {
            range.start += 1;
        }
        while range.start < range.end && !is_boundary(&self.text, range.end) {
            range.end -= 1;
        }
        let Some(tree) = self.tree.as_ref().filter(|_| !range.is_empty()) else {
            return Vec::new();
        };
        // Inspect nearby shift tokens too, in case a launch delimiter crosses the
        // requested byte range. Seek into the tree instead of scanning earlier lines.
        let (scan_start, scan_end) = (range.start.saturating_sub(2), range.end.saturating_add(2));
        let mut cursor = tree.walk();
        let mut spans: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        loop {
            let node = cursor.node();
            if node.start_byte() >= scan_end {
                break;
            }
            if node.end_byte() > scan_start && !node.is_missing() {
                if let Some(kind) = token_kind(node, &self.text) {
                    let launch = (kind == "operator")
                        .then(|| launch_delimiter(node, &self.text))
                        .flatten();
                    let (raw, kind) = match &launch {
                        Some(span) => (span.clone(), "keyword"),
                        None => (node.byte_range(), kind),
                    };
                    let mut span = raw.start.max(range.start)..raw.end.min(range.end);
                    if span.start < span.end
                        && let Some(style) = theme
                            .style(kind)
                            .filter(|s| *s != HighlightStyle::default())
                    {
                        if launch.is_some() {
                            // A preceding single angle may belong to this launch.
                            while spans.last().is_some_and(|(r, _)| r.start >= span.start) {
                                spans.pop();
                            }
                            if let Some((prev, _)) = spans.last_mut() {
                                prev.end = prev.end.min(span.start);
                            }
                        } else if let Some((prev, _)) = spans.last() {
                            span.start = span.start.max(prev.end);
                        }
                        if span.start < span.end {
                            spans.push((span, style));
                        }
                    }
                } else if cursor.goto_first_child_for_byte(scan_start).is_some() {
                    continue;
                }
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return spans;
                }
            }
        }
        spans
    }
}

fn token_kind(node: Node<'_>, text: &Rope) -> Option<&'static str> {
    let kind = node.kind();
    Some(match kind {
        // Stop descending at literals/comments so CUDA-looking text inside them
        // cannot be mistaken for device code or launch punctuation.
        "comment" => "comment",
        "string_literal" | "raw_string_literal" | "char_literal" | "system_lib_string"
        | "string_content" | "raw_string_content" => "string",
        "escape_sequence" => "string.escape",
        "number_literal" => "number",
        "true" | "false" => "boolean",
        "null" | "nullptr" => "constant",
        "preproc_directive" => "preproc",
        "identifier" | "type_identifier" | "field_identifier" | "namespace_identifier" => {
            if let Some(word) = short_text(node, text)
                && let Some(style) = cuda_word_kind(node, &word)
            {
                return Some(style);
            }
            if is_function_name(node, text) {
                "function"
            } else {
                match kind {
                    "type_identifier" => "type",
                    "field_identifier" => "property",
                    _ => return None,
                }
            }
        }
        "statement_identifier" => "label",
        "primitive_type" | "sized_type_specifier" | "auto" => "type",
        "alignas" | "alignof" | "asm" | "break" | "case" | "catch" | "class" | "co_await"
        | "co_return" | "co_yield" | "concept" | "const" | "consteval" | "constexpr"
        | "constinit" | "continue" | "decltype" | "default" | "delete" | "do" | "else" | "enum"
        | "explicit" | "extern" | "final" | "for" | "friend" | "goto" | "if" | "inline"
        | "mutable" | "namespace" | "new" | "noexcept" | "operator" | "override" | "private"
        | "protected" | "public" | "register" | "requires" | "return" | "sizeof" | "static"
        | "static_assert" | "struct" | "switch" | "template" | "this" | "thread_local"
        | "throw" | "try" | "typedef" | "typename" | "union" | "using" | "virtual" | "volatile"
        | "while" => "keyword",
        "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "~" | "!" | "=" | "<" | ">" | "<<"
        | ">>" | "==" | "!=" | "<=" | ">=" | "<=>" | "&&" | "||" | "++" | "--" | "+=" | "-="
        | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" | "->" | "->*" | ".*" | "?" => {
            "operator"
        }
        _ if kind.starts_with('#') => "preproc",
        _ => return None,
    })
}

fn short_text<'a>(node: Node<'_>, text: &'a Rope) -> Option<Cow<'a, str>> {
    let range = node.byte_range();
    if range.len() > 48 {
        return None;
    }
    let (chunk, start) = text.chunk(range.start);
    Some(match chunk.get(range.start - start..range.end - start) {
        Some(word) => Cow::Borrowed(word),
        None => Cow::Owned(text.slice(range).to_string()),
    })
}

fn cuda_word_kind(node: Node<'_>, word: &str) -> Option<&'static str> {
    match word {
        "__host__" | "__device__" | "__global__" | "__shared__" | "__constant__"
        | "__managed__" | "__grid_constant__" | "__launch_bounds__" | "__maxnreg__"
        | "__forceinline__" | "__noinline__" | "__restrict__" | "__align__" | "__tile__"
        | "__tile_global__" => return Some("keyword"),
        // C++ recovery sometimes tags real types as identifiers after a CUDA qualifier.
        "void" | "bool" | "char" | "short" | "int" | "long" | "float" | "double" | "signed"
        | "unsigned" | "dim3" | "__half" | "__half2" | "__nv_bfloat16" | "__nv_bfloat162"
        | "cudaError_t" | "cudaStream_t" | "cudaEvent_t" => return Some("type"),
        "cudaTextureObject_t" => return Some("type"),
        "__CUDA_ARCH__" | "__CUDA_ARCH_LIST__" | "__CUDACC__" | "__CUDACC_RTC__"
        | "CUDA_VERSION" | "CUDART_VERSION" => return Some("constant"),
        _ => {}
    }
    if word
        .strip_suffix(['2', '3', '4'])
        .is_some_and(|b| matches!(b, "float" | "double" | "int" | "uint"))
    {
        return Some("type");
    }
    if word
        .strip_prefix("__CUDACC_VER_")
        .is_some_and(|s| matches!(s, "MAJOR__" | "MINOR__" | "BUILD__"))
    {
        return Some("constant");
    }
    if !is_bare(node) {
        return None;
    }
    let is_builtin = match word {
        "threadIdx" | "blockIdx" | "blockDim" | "gridDim" | "warpSize" | "__syncthreads"
        | "__syncwarp" | "__activemask" | "__threadfence" | "__fmaf_rn" | "__fadd_rn"
        | "__fmul_rn" | "__popc" | "__clz" | "__ldg" | "__float2half" | "__half2float" => true,
        _ => {
            word.strip_prefix("__syncthreads_")
                .is_some_and(|s| matches!(s, "count" | "and" | "or"))
                || word
                    .strip_prefix("__threadfence_")
                    .is_some_and(|s| matches!(s, "block" | "system"))
                || word.strip_suffix("_sync").is_some_and(|p| match p {
                    "__shfl" | "__shfl_up" | "__shfl_down" | "__shfl_xor" | "__ballot"
                    | "__all" | "__any" => true,
                    _ => false,
                })
                || word.strip_prefix("atomic").is_some_and(|s| {
                    matches!(
                        s,
                        "Add" | "Sub" | "Exch" | "CAS" | "Min" | "Max" | "And" | "Or" | "Xor"
                    )
                })
        }
    };
    is_builtin.then_some("variable.special")
}

fn is_bare(node: Node<'_>) -> bool {
    matches!(node.kind(), "identifier" | "type_identifier")
        && node
            .parent()
            .is_none_or(|p| p.kind() != "qualified_identifier")
}

fn is_function_name(mut node: Node<'_>, text: &Rope) -> bool {
    while let Some(parent) = node.parent() {
        let field = match parent.kind() {
            "call_expression" => "function",
            "function_declarator" => "declarator",
            "preproc_function_def" | "template_function" | "template_method" => "name",
            "binary_expression" => {
                return parent.child_by_field_name("left") == Some(node)
                    && parent
                        .child_by_field_name("operator")
                        .filter(|op| op.kind() == "<<")
                        .is_some_and(|op| launch_delimiter(op, text).is_some());
            }
            "qualified_identifier" | "field_expression" => {
                let f = if parent.kind() == "qualified_identifier" {
                    "name"
                } else {
                    "field"
                };
                if parent.child_by_field_name(f) != Some(node) {
                    return false;
                }
                node = parent;
                continue;
            }
            _ => return false,
        };
        return parent.child_by_field_name(field) == Some(node);
    }
    false
}

fn launch_delimiter(node: Node<'_>, text: &Rope) -> Option<Range<usize>> {
    let (start, end) = (node.start_byte(), node.end_byte());
    // In C++ recovery CUDA launches contain a shift token plus one adjacent
    // angle. Real nested C++ templates close with individual '>' tokens.
    match node.kind() {
        "<<" if text.get_byte(end) == Some(b'<') => Some(start..end + 1),
        ">>" if start > 0 && text.get_byte(start - 1) == Some(b'>') => Some(start - 1..end),
        ">>" if text.get_byte(end) == Some(b'>') => Some(start..end + 1),
        _ => None,
    }
}

fn is_boundary(text: &Rope, offset: usize) -> bool {
    text.get_byte(offset).is_none_or(|b| b & 0xc0 != 0x80)
}

fn matching_bytes(a: &[u8], b: &[u8], rev: bool) -> usize {
    if a == b {
        a.len()
    } else if rev {
        a.iter()
            .rev()
            .zip(b.iter().rev())
            .take_while(|(x, y)| x == y)
            .count()
    } else {
        a.iter().zip(b).take_while(|(x, y)| x == y).count()
    }
}

/// Find one enclosing edit between two snapshots, scanning shared prefix/suffix by chunk.
fn rope_edit(old: &Rope, new: &Rope) -> Option<InputEdit> {
    let (limit, mut start) = (old.len().min(new.len()), 0);
    while start < limit {
        let ((a, a0), (b, b0)) = (old.chunk(start), new.chunk(start));
        let (a, b) = (&a.as_bytes()[start - a0..], &b.as_bytes()[start - b0..]);
        let len = a.len().min(b.len()).min(limit - start);
        let same = matching_bytes(&a[..len], &b[..len], false);
        start += same;
        if same < len {
            break;
        }
    }
    if start == old.len() && start == new.len() {
        return None;
    }
    while !is_boundary(old, start) || !is_boundary(new, start) {
        start -= 1;
    }
    let (mut old_end, mut new_end) = (old.len(), new.len());
    while old_end > start && new_end > start {
        let ((a, a0), (b, b0)) = (old.chunk(old_end - 1), new.chunk(new_end - 1));
        let (a, b) = (&a.as_bytes()[..old_end - a0], &b.as_bytes()[..new_end - b0]);
        let len = a
            .len()
            .min(b.len())
            .min(old_end - start)
            .min(new_end - start);
        let same = matching_bytes(&a[a.len() - len..], &b[b.len() - len..], true);
        old_end -= same;
        new_end -= same;
        if same < len {
            break;
        }
    }
    while !is_boundary(old, old_end) || !is_boundary(new, new_end) {
        old_end += 1;
        new_end += 1;
    }
    Some(InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: old.offset_to_point(start),
        old_end_position: old.offset_to_point(old_end),
        new_end_position: new.offset_to_point(new_end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::{DocumentHighlights, LineSource, language_for_path};
    use std::path::Path;

    fn fixture_theme() -> HighlightTheme {
        let mut theme = (*HighlightTheme::default_dark()).clone();
        theme.style.syntax = serde_json::from_value(serde_json::json!({
            "keyword": {"color": gpui::rgba(0xCC99FFFF)},
            "function": {"color": gpui::rgba(0x99CCFFFF)},
            "operator": {"color": gpui::rgba(0x99FFCCFF)},
            "variable.special": {"color": gpui::rgba(0xFFAABBFF)},
            "type": {"color": gpui::rgba(0xFFDDAAFF)},
            "string": {"color": gpui::rgba(0xAAFFAAFF)},
            "number": {"color": gpui::rgba(0xFFBB88FF)},
            "preproc": {"color": gpui::rgba(0xAACCFFFF)},
            "constant": {"color": gpui::rgba(0xFFEEAAFF)},
            "comment": {"color": gpui::rgba(0x777799FF)},
            "property": {"color": gpui::rgba(0xEEEEDDFF)},
        }))
        .unwrap();
        theme
    }

    #[test]
    fn cuda_file_highlights_real_tokens_and_leaves_literals_and_members_alone() {
        let code = r#"#include <cuda_runtime.h>
#if __CUDA_ARCH__ >= 800
namespace kernels {
template <typename T>
__global__ void saxpy(T* y, const T* x, T a) {
    __shared__ float scratch[32];
    const auto i = blockIdx.x * blockDim.x + threadIdx.x;
    scratch[threadIdx.x] = __fmaf_rn(a, x[i], y[i]);
    __syncthreads();
}
}
#endif
void launch(float* y, float* x, Cfg cfg) {
    kernels::saxpy<float><<<
        choose_grid<A<B<C>>>(),
        dim3(128, 1, 1), 0, cfg.stream
    >>>(y, x, 0.5f);
    auto label = R"tag(__global__ é <<< threadIdx >>>)tag";
    const char* copy = "__device__ <<< __syncthreads >>>";
    /* __shared__ <<< warpSize >>> */
    auto member = cfg.threadIdx;
}
"#;
        let lang = language_for_path(Path::new("demo.CUH")).unwrap();
        let theme = fixture_theme();
        let doc = DocumentHighlights::parse(code, lang);
        let spans = doc.styles(0..code.len(), &theme);
        let style_at = |start: usize, token: &str, name: &str| {
            let (end, style) = (start + token.len(), theme.style(name).unwrap());
            assert!(
                spans
                    .iter()
                    .any(|(r, s)| r.start <= start && end <= r.end && *s == style),
                "{token:?} at {start} did not receive {name}"
            );
        };
        for (tok, name) in [
            ("#include", "preproc"),
            ("<cuda_runtime.h>", "string"),
            ("__CUDA_ARCH__", "constant"),
            ("800", "number"),
            ("__global__", "keyword"),
            ("saxpy", "function"),
            ("__shared__", "keyword"),
            ("float", "type"),
            ("blockIdx", "variable.special"),
            ("threadIdx", "variable.special"),
            ("__fmaf_rn", "variable.special"),
            ("__syncthreads", "variable.special"),
            ("<<<", "keyword"),
            ("dim3", "type"),
            ("0.5f", "number"),
            ("é <<< threadIdx", "string"),
            ("__device__ <<< __syncthreads", "string"),
            ("__shared__ <<< warpSize", "comment"),
        ] {
            style_at(code.find(tok).unwrap(), tok, name);
        }
        style_at(code.find(">>>(y").unwrap(), ">>>", "keyword");
        style_at(code.find("C>>>").unwrap() + 1, ">", "operator");
        style_at(
            code.find("cfg.threadIdx").unwrap() + 4,
            "threadIdx",
            "property",
        );

        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        let start = code.find(">>>(y").unwrap();
        assert_eq!(
            doc.styles(start + 1..start + 3, &theme),
            vec![(start + 1..start + 3, theme.style("keyword").unwrap())]
        );
    }

    #[test]
    fn cuda_diff_line_styles_keep_multiline_context_and_relative_offsets() {
        let theme = fixture_theme();
        let lines = [
            Some("/* élite"),
            None,
            Some("threadIdx >>> __shared__ */"),
            Some("__global__ void sample() {"),
            Some("    sample<<<1, 16>>>();"),
            Some("}"),
        ];
        let highlighted = LineSource::new(lines).highlight("cuda");
        assert!(highlighted.styles(1, &theme).is_empty());
        assert_eq!(
            highlighted.styles(2, &theme),
            vec![(0..lines[2].unwrap().len(), theme.style("comment").unwrap())]
        );
        let launch = highlighted.styles(4, &theme);
        assert!(launch.contains(&(10..13, theme.style("keyword").unwrap())));
        assert!(launch.contains(&(18..21, theme.style("keyword").unwrap())));
    }

    #[test]
    fn cuda_viewport_slice_keeps_context_inside_a_long_wrapped_line() {
        let theme = fixture_theme();
        let prefix = "/* first line\n".to_owned() + &"CUDA-looking comment text ".repeat(200);
        let code = format!("{prefix} threadIdx >>> __shared__ */\n");
        let doc = DocumentHighlights::parse(&code, "cuda");
        let start = code.find("threadIdx").unwrap();
        let end = start + "threadIdx >>> __shared__".len();
        assert_eq!(
            doc.styles(start..end, &theme),
            vec![(start..end, theme.style("comment").unwrap())]
        );
    }

    #[test]
    fn cuda_incremental_reparse_matches_fresh_with_utf8_and_multiline_edits() {
        let theme = fixture_theme();
        let prefix = "// non-ASCII geometry\n".repeat(400);
        let old = format!("{prefix}/* êé */\n__global__ void k() {{ __syncwarp(); }}\n");
        let new =
            format!("{prefix}/* éê\n * __shared__ */\n__global__ void k() {{ k<<<1, 8>>>(); }}\n");
        let mut parsed = DocumentHighlights::parse(&old, "cuda");
        let fresh = DocumentHighlights::parse(&new, "cuda");
        let rope = Rope::from_str(&new);
        for _ in 0..2 {
            parsed.reparse(&rope);
            assert_eq!(
                parsed.styles(0..new.len(), &theme),
                fresh.styles(0..new.len(), &theme)
            );
        }
    }
}
