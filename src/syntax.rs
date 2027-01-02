//! Language metadata and per-line highlighting on top of GPUI Component's
//! tree-sitter `SyntaxHighlighter`, shared by the file editor and diff view.

use std::ops::Range;
use std::path::Path;
use std::sync::Once;

use gpui::HighlightStyle;
use gpui_component::highlighter::{HighlightTheme, LanguageRegistry, SyntaxHighlighter};
use gpui_component::input::Rope;

mod cuda;

#[derive(Clone, Copy)]
pub(crate) enum CommentSyntax {
    Line(&'static str),
    Block(&'static str, &'static str),
}

#[derive(Clone, Copy)]
pub(crate) struct LanguageSpec {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) exts: &'static [&'static str],
    pub(crate) use_tabs: bool,
    pub(crate) tab_width: usize,
    pub(crate) comment: Option<CommentSyntax>,
}

const SLASH: Option<CommentSyntax> = Some(CommentSyntax::Line("//"));
const HASH: Option<CommentSyntax> = Some(CommentSyntax::Line("#"));
const HTML: Option<CommentSyntax> = Some(CommentSyntax::Block("<!--", "-->"));

const LANGUAGES: &[LanguageSpec] = &[
    LanguageSpec {
        id: "rust",
        name: "Rust",
        exts: &["rs"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "javascript",
        name: "JavaScript",
        exts: &["js", "mjs", "cjs", "jsx"],
        use_tabs: false,
        tab_width: 2,
        comment: SLASH,
    },
    LanguageSpec {
        id: "typescript",
        name: "TypeScript",
        exts: &["ts", "mts", "cts"],
        use_tabs: false,
        tab_width: 2,
        comment: SLASH,
    },
    LanguageSpec {
        id: "tsx",
        name: "TSX",
        exts: &["tsx"],
        use_tabs: false,
        tab_width: 2,
        comment: SLASH,
    },
    LanguageSpec {
        id: "json",
        name: "JSON",
        exts: &["json", "jsonc"],
        use_tabs: false,
        tab_width: 2,
        comment: None,
    },
    LanguageSpec {
        id: "python",
        name: "Python",
        exts: &["py", "pyi", "pyw"],
        use_tabs: false,
        tab_width: 4,
        comment: HASH,
    },
    LanguageSpec {
        id: "go",
        name: "Go",
        exts: &["go"],
        use_tabs: true,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "c",
        name: "C",
        exts: &["c", "h"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "cpp",
        name: "C++",
        exts: &[
            "cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "inl", "ipp", "tpp", "tcc",
            "ixx", "cppm", "ccm", "cxxm", "c++m",
        ],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "cuda",
        name: "CUDA C++",
        exts: &["cu", "cuh"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "csharp",
        name: "C#",
        exts: &["cs"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "java",
        name: "Java",
        exts: &["java"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "ruby",
        name: "Ruby",
        exts: &["rb", "rake", "gemspec"],
        use_tabs: false,
        tab_width: 2,
        comment: HASH,
    },
    LanguageSpec {
        id: "scala",
        name: "Scala",
        exts: &["scala"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "swift",
        name: "Swift",
        exts: &["swift"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "zig",
        name: "Zig",
        exts: &["zig"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "elixir",
        name: "Elixir",
        exts: &["ex", "exs"],
        use_tabs: false,
        tab_width: 2,
        comment: HASH,
    },
    LanguageSpec {
        id: "html",
        name: "HTML",
        exts: &["html", "htm"],
        use_tabs: false,
        tab_width: 2,
        comment: HTML,
    },
    LanguageSpec {
        id: "css",
        name: "CSS",
        exts: &["css"],
        use_tabs: false,
        tab_width: 2,
        comment: Some(CommentSyntax::Block("/*", "*/")),
    },
    LanguageSpec {
        id: "markdown",
        name: "Markdown",
        exts: &["md", "markdown"],
        use_tabs: false,
        tab_width: 2,
        comment: HTML,
    },
    LanguageSpec {
        id: "toml",
        name: "TOML",
        exts: &["toml"],
        use_tabs: false,
        tab_width: 2,
        comment: HASH,
    },
    LanguageSpec {
        id: "yaml",
        name: "YAML",
        exts: &["yaml", "yml"],
        use_tabs: false,
        tab_width: 2,
        comment: HASH,
    },
    LanguageSpec {
        id: "sql",
        name: "SQL",
        exts: &["sql"],
        use_tabs: false,
        tab_width: 4,
        comment: Some(CommentSyntax::Line("--")),
    },
    LanguageSpec {
        id: "proto",
        name: "Protobuf",
        exts: &["proto"],
        use_tabs: false,
        tab_width: 4,
        comment: SLASH,
    },
    LanguageSpec {
        id: "graphql",
        name: "GraphQL",
        exts: &["graphql", "gql"],
        use_tabs: false,
        tab_width: 4,
        comment: HASH,
    },
    LanguageSpec {
        id: "bash",
        name: "Shell",
        exts: &["sh", "bash", "zsh"],
        use_tabs: false,
        tab_width: 4,
        comment: HASH,
    },
    LanguageSpec {
        id: "make",
        name: "Makefile",
        exts: &["mk"],
        use_tabs: true,
        tab_width: 4,
        comment: HASH,
    },
    LanguageSpec {
        id: "cmake",
        name: "CMake",
        exts: &["cmake"],
        use_tabs: false,
        tab_width: 4,
        comment: HASH,
    },
    LanguageSpec {
        id: "diff",
        name: "Diff",
        exts: &["diff", "patch"],
        use_tabs: false,
        tab_width: 4,
        comment: None,
    },
    LanguageSpec {
        id: "erb",
        name: "ERB",
        exts: &["erb"],
        use_tabs: false,
        tab_width: 2,
        comment: HTML,
    },
    LanguageSpec {
        id: "ejs",
        name: "EJS",
        exts: &["ejs"],
        use_tabs: false,
        tab_width: 2,
        comment: HTML,
    },
];

pub(crate) fn language_spec(id: &str) -> Option<&'static LanguageSpec> {
    LANGUAGES.iter().find(|spec| spec.id == id)
}

pub(crate) fn language_for_path(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if name.eq_ignore_ascii_case("CMakeLists.txt")
        || name.eq_ignore_ascii_case("CMakeLists.txt.in")
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("in"))
            && path
                .file_stem()
                .and_then(|stem| Path::new(stem).extension())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cmake"))
    {
        return Some("cmake");
    }
    let by_name = match name {
        "Makefile" | "makefile" | "GNUmakefile" => Some("make"),
        ".clang-format" | "_clang-format" | ".clang-tidy" | ".clangd" => Some("yaml"),
        "Cargo.lock" | "Pipfile" => Some("toml"),
        "Gemfile" | "Rakefile" | "Guardfile" => Some("ruby"),
        ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile" | ".zshrc" => Some("bash"),
        _ => None,
    };
    if by_name.is_some() {
        return by_name;
    }
    let ext = path.extension()?.to_str()?;
    language_for_extension(ext)
}

pub(crate) fn language_for_extension(ext: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|spec| spec.exts.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        .map(|spec| spec.id)
}

pub(crate) fn language_display_name(language: Option<&str>) -> &'static str {
    language
        .and_then(language_spec)
        .map_or("Plain Text", |spec| spec.name)
}

/// Whole-document syntax tree. Kept alive across edits so tree-sitter queries
/// are compiled once per document rather than on every edit debounce.
pub(crate) struct DocumentHighlights {
    language: &'static str,
    highlighter: DocumentHighlighter,
    byte_len: usize,
}

enum DocumentHighlighter {
    Component(SyntaxHighlighter),
    Cuda(cuda::CudaHighlights),
}

fn grammar_for_highlighting(language: &'static str) -> &'static str {
    // Keep the custom registrations private to Zeod's code surfaces.
    // Component ships an empty CMake query, and its C++ query only has the C++
    // additions (not the common C-family tokens).
    let (grammar, alias, extra, init) = match language {
        "cpp" | "cuda" => {
            static INIT: Once = Once::new();
            (
                "cpp",
                "zeod-cpp",
                include_str!("syntax/cpp-common.scm"),
                &INIT,
            )
        }
        "cmake" => {
            static INIT: Once = Once::new();
            (
                "cmake",
                "zeod-cmake",
                include_str!("syntax/cmake.scm"),
                &INIT,
            )
        }
        other => return other,
    };
    init.call_once(|| {
        let registry = LanguageRegistry::singleton();
        if let Some(mut config) = registry.language(grammar) {
            config.name = alias.into();
            config.highlights = if config.highlights.is_empty() {
                extra.into()
            } else {
                format!("{}\n{extra}", config.highlights).into()
            };
            registry.register(alias, &config);
        }
    });
    alias
}

impl DocumentHighlights {
    pub(crate) fn parse_rope(rope: &Rope, language: &'static str) -> Self {
        let highlighter = if language == "cuda"
            && let Some(cuda) = cuda::CudaHighlights::new(rope)
        {
            DocumentHighlighter::Cuda(cuda)
        } else {
            let mut component = SyntaxHighlighter::new(grammar_for_highlighting(language));
            component.update(None, rope);
            DocumentHighlighter::Component(component)
        };
        Self {
            language,
            highlighter,
            byte_len: rope.len(),
        }
    }

    pub(crate) fn parse(text: &str, language: &'static str) -> Self {
        Self::parse_rope(&Rope::from_str(text), language)
    }

    pub(crate) fn language(&self) -> &'static str {
        self.language
    }

    /// Re-parses `rope` reusing the already-compiled tree-sitter queries.
    pub(crate) fn reparse(&mut self, rope: &Rope) {
        match &mut self.highlighter {
            DocumentHighlighter::Component(component) => component.update(None, rope),
            DocumentHighlighter::Cuda(cuda) => cuda.reparse(rope),
        }
        self.byte_len = rope.len();
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Styled byte ranges within `range` (document-absolute), ascending and non-overlapping.
    pub(crate) fn styles(
        &self,
        range: Range<usize>,
        theme: &HighlightTheme,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let start = range.start.min(self.byte_len);
        let end = range.end.min(self.byte_len);
        if start >= end {
            return Vec::new();
        }
        match &self.highlighter {
            DocumentHighlighter::Component(component) => component
                .styles(&(start..end), theme)
                .into_iter()
                .filter(|(_, style)| *style != HighlightStyle::default())
                .collect(),
            DocumentHighlighter::Cuda(cuda) => cuda.styles(start..end, theme),
        }
    }
}

/// Lines of one text version joined for parsing, keeping row indexes aligned.
pub(crate) struct LineSource {
    text: String,
    lines: Vec<Option<Range<usize>>>,
}

impl LineSource {
    pub(crate) fn new<'a>(lines: impl IntoIterator<Item = Option<&'a str>>) -> Self {
        let iter = lines.into_iter();
        let (low, _) = iter.size_hint();
        let mut text = String::with_capacity(low * 48);
        let lines = iter
            .map(|line| {
                let line = line?;
                let start = text.len();
                text.push_str(line);
                let range = start..text.len();
                text.push('\n');
                Some(range)
            })
            .collect();
        Self { text, lines }
    }

    pub(crate) fn highlight(self, language: &'static str) -> LineHighlights {
        LineHighlights {
            doc: DocumentHighlights::parse(&self.text, language),
            lines: self.lines,
        }
    }
}

pub(crate) struct LineHighlights {
    doc: DocumentHighlights,
    lines: Vec<Option<Range<usize>>>,
}

impl LineHighlights {
    pub(crate) fn styles(
        &self,
        line: usize,
        theme: &HighlightTheme,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let Some(Some(range)) = self.lines.get(line) else {
            return Vec::new();
        };
        let base = range.start;
        self.doc
            .styles(range.clone(), theme)
            .into_iter()
            .map(|(span, style)| (span.start - base..span.end - base, style))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_come_from_file_names_then_extensions() {
        let lang = |p: &str| language_for_path(Path::new(p));
        assert_eq!(lang("src/main.rs"), Some("rust"));
        assert_eq!(lang("SRC/MAIN.RS"), Some("rust"));
        assert_eq!(lang("web/app.tsx"), Some("tsx"));
        assert_eq!(lang("kernel.cu"), Some("cuda"));
        assert_eq!(lang("KERNEL.CUH"), Some("cuda"));
        assert_eq!(lang("kernel.cpp"), Some("cpp"));
        assert_eq!(language_display_name(lang("kernel.cuh")), "CUDA C++");
        assert_eq!(lang("config.jsonc"), Some("json"));
        assert_eq!(lang("Makefile"), Some("make"));
        assert_eq!(lang("build/CMakeLists.txt"), Some("cmake"));
        assert_eq!(lang("build/cmakelists.TXT"), Some("cmake"));
        assert_eq!(lang("cmake/CMakeLists.txt.in"), Some("cmake"));
        assert_eq!(lang("cmake/PackageConfig.CMake.In"), Some("cmake"));
        assert_eq!(lang("cmake/toolchain.cmake"), Some("cmake"));
        assert_eq!(lang("manifest.txt.in"), None);
        assert_eq!(lang("path/engine.IXx"), Some("cpp"));
        assert_eq!(lang("path/engine.cppm"), Some("cpp"));
        assert_eq!(lang("path/engine.HPP"), Some("cpp"));
        assert_eq!(lang("path/engine.ipp"), Some("cpp"));
        assert_eq!(lang("path/engine.inl"), Some("cpp"));
        assert_eq!(lang("path/api.h"), Some("c"));
        assert_eq!(lang("path/.clangd"), Some("yaml"));
        assert_eq!(lang("path/.clang-tidy"), Some("yaml"));
        assert_eq!(lang("path/_clang-format"), Some("yaml"));
        assert_eq!(lang("Cargo.lock"), Some("toml"));
        assert_eq!(lang("notes.txt"), None);
        assert_eq!(lang("LICENSE"), None);
        assert_eq!(lang("archive.tar.gz"), None);
    }

    #[test]
    fn every_detected_language_has_a_registered_grammar() {
        for spec in LANGUAGES {
            let grammar = if spec.id == "cuda" { "cpp" } else { spec.id };
            assert!(
                LanguageRegistry::singleton().language(grammar).is_some(),
                "{} is not registered",
                spec.id
            );
        }
    }

    #[test]
    fn cpp_and_cmake_queries_compile_against_the_bundled_grammars() {
        for language in ["cpp", "cmake"] {
            let config = LanguageRegistry::singleton()
                .language(grammar_for_highlighting(language))
                .unwrap();
            tree_sitter::Query::new(&config.language, &config.highlights).unwrap();
        }
    }

    #[test]
    fn cpp_editor_styles_cover_common_tokens_as_well_as_cpp_keywords() {
        let text = r#"#include <vector>
#define MAX_ITEMS 16
// héader
struct Box {
    int items;
    ~Box();
    void reset(int a, int b);
};
template <typename T> int size(T value) {
    const char* msg = "a\nb\tc";
    return value.count() + value.get<int>() + 42;
}
"#;
        let doc = DocumentHighlights::parse(text, "cpp");
        let mut theme = HighlightTheme::default_dark().as_ref().clone();
        theme.style.syntax = crate::theme::syntax::colors();
        let styles = doc.styles(0..text.len(), &theme);
        for (needle, kind) in [
            ("#include", "preproc"),
            ("<vector>", "string"),
            ("MAX_ITEMS", "constant"),
            ("// héader", "comment"),
            ("items", "property"),
            ("reset", "function"),
            ("template", "keyword"),
            ("int", "type"),
            ("return", "keyword"),
            ("count", "function"),
            ("get", "function"),
            ("\\n", "string.escape"),
            ("\\t", "string.escape"),
            ("42", "number"),
        ] {
            assert_styled(text, &styles, &theme, needle, kind);
        }
        // Adjacent identical captures must not bleed across intervening tokens.
        assert_unstyled(text, &styles, text.find("a, int").unwrap(), "a");
        assert_styled_at(
            text,
            &styles,
            &theme,
            text.find("b\\t").unwrap(),
            "b",
            "string",
        );
    }

    #[test]
    fn cmake_editor_styles_cover_commands_comments_and_references() {
        let text = r#"# Configure demo
project(example LANGUAGES CXX)
function(build_demo name)
    IF(WIN32)
        set(LIST "a" plain "b")
        message("héllo ${PROJECT_NAME} mid ${FLAG}")
    ENDIF()
endfunction()
"#;
        let doc = DocumentHighlights::parse(text, "cmake");
        let mut theme = HighlightTheme::default_dark().as_ref().clone();
        theme.style.syntax = crate::theme::syntax::colors();
        let styles = doc.styles(0..text.len(), &theme);
        for (needle, kind) in [
            ("# Configure demo", "comment"),
            ("project", "function"),
            ("build_demo", "function"),
            ("IF", "keyword"),
            ("héllo", "string"),
            (" mid ", "string"),
            ("PROJECT_NAME", "property"),
            ("FLAG", "property"),
        ] {
            assert_styled(text, &styles, &theme, needle, kind);
        }
        assert_unstyled(text, &styles, text.find("plain").unwrap(), "plain");
    }

    fn assert_styled(
        text: &str,
        styles: &[(Range<usize>, HighlightStyle)],
        theme: &HighlightTheme,
        needle: &str,
        kind: &str,
    ) {
        assert_styled_at(
            text,
            styles,
            theme,
            text.find(needle).unwrap(),
            needle,
            kind,
        );
    }

    fn assert_styled_at(
        _text: &str,
        styles: &[(Range<usize>, HighlightStyle)],
        theme: &HighlightTheme,
        start: usize,
        needle: &str,
        kind: &str,
    ) {
        let expected = theme.style(kind).unwrap();
        assert_ne!(expected, HighlightStyle::default());
        assert!(
            styles.iter().any(|(r, style)| {
                r.start <= start && r.end >= start + needle.len() && *style == expected
            }),
            "expected {needle} at {start} to be styled as {kind}"
        );
    }

    fn assert_unstyled(
        _text: &str,
        styles: &[(Range<usize>, HighlightStyle)],
        start: usize,
        needle: &str,
    ) {
        let end = start + needle.len();
        assert!(
            !styles.iter().any(|(r, _)| r.start < end && r.end > start),
            "expected {needle} at {start}..{end} to remain unstyled"
        );
    }

    #[test]
    fn highlights_stay_relative_to_each_line_and_skip_missing_lines() {
        let source = LineSource::new([
            Some("// héllo"),
            None,
            Some("fn main() { let answer = 42; }"),
        ]);
        let highlights = source.highlight("rust");
        let theme = HighlightTheme::default_dark();

        assert!(highlights.styles(1, &theme).is_empty());
        assert!(highlights.styles(9, &theme).is_empty());
        assert_eq!(highlights.styles(0, &theme)[0].0, 0.."// héllo".len());

        let code = "fn main() { let answer = 42; }";
        let spans = highlights.styles(2, &theme);
        let kw = spans
            .iter()
            .find(|(r, _)| &code[r.clone()] == "fn")
            .unwrap();
        let num = spans
            .iter()
            .find(|(r, _)| &code[r.clone()] == "42")
            .unwrap();
        assert_ne!(kw.1, num.1);
        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        assert!(spans.iter().all(|(r, _)| r.end <= code.len()));
    }
}
