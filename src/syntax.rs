//! Keyword-level syntax highlighting: keywords, types, strings, comments,
//! numbers and a few cheap heuristics (calls, constants, attributes), from a
//! small table per language. No parser and no language server: each line is
//! scanned once, with a little state carried across lines for block
//! comments, multi-line strings, HTML tags and Markdown code fences.

use std::ops::Range;

use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};

/// What a stretch of text is, for its color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Keyword,
    Type,
    Function,
    String,
    Comment,
    Number,
    Constant,
    /// Macros, attributes, decorators, preprocessor lines.
    Macro,
    /// Keys in YAML, TOML and JSON; CSS properties; HTML attributes.
    Property,
    /// `$shell`, `$php` and `@ruby` variables.
    Variable,
    /// HTML and XML tag names.
    Tag,
    Heading,
    Bold,
    Italic,
    Link,
    /// Markdown list markers and quotes.
    Punctuation,
}

impl Token {
    pub fn style(self) -> Style {
        let palette = palette();
        let fg = |value: Option<u32>| match value {
            Some(value) => Style::new().fg(rgb(value)),
            None => Style::new(),
        };
        let colors = palette.colors;
        match self {
            Token::Keyword => fg(colors.map(|c| c.keyword)),
            Token::Type => fg(colors.map(|c| c.kind)),
            Token::Function => fg(colors.map(|c| c.function)),
            Token::String => fg(colors.map(|c| c.string)),
            Token::Comment => fg(colors.map(|c| c.comment)).add_modifier(Modifier::ITALIC),
            Token::Number | Token::Constant | Token::Punctuation => fg(colors.map(|c| c.number)),
            Token::Macro => fg(colors.map(|c| c.macro_)),
            Token::Property => fg(colors.map(|c| c.property)),
            Token::Variable | Token::Tag => fg(colors.map(|c| c.variable)),
            Token::Heading => fg(colors.map(|c| c.function)).add_modifier(Modifier::BOLD),
            Token::Bold => Style::new().add_modifier(Modifier::BOLD),
            Token::Italic => Style::new().add_modifier(Modifier::ITALIC),
            Token::Link => fg(colors.map(|c| c.link)).add_modifier(Modifier::UNDERLINED),
        }
    }
}

fn rgb(value: u32) -> Color {
    Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// The colors of one syntax theme, as `0xRRGGBB`.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    keyword: u32,
    kind: u32,
    function: u32,
    string: u32,
    comment: u32,
    number: u32,
    macro_: u32,
    property: u32,
    variable: u32,
    link: u32,
    /// Backgrounds of added and removed lines in diffs.
    added: u32,
    removed: u32,
}

/// A syntax theme; `colors` is `None` for no highlighting.
#[derive(Debug)]
pub struct Palette {
    pub name: &'static str,
    colors: Option<Colors>,
}

impl Palette {
    /// The backgrounds of added and removed diff lines.
    pub fn diff_backgrounds(&self) -> Option<(Color, Color)> {
        self.colors.map(|c| (rgb(c.added), rgb(c.removed)))
    }
}

#[allow(clippy::too_many_arguments)]
const fn colors(
    keyword: u32,
    kind: u32,
    function: u32,
    string: u32,
    comment: u32,
    number: u32,
    macro_: u32,
    property: u32,
    variable: u32,
    link: u32,
    added: u32,
    removed: u32,
) -> Option<Colors> {
    Some(Colors {
        keyword,
        kind,
        function,
        string,
        comment,
        number,
        macro_,
        property,
        variable,
        link,
        added,
        removed,
    })
}

pub const PALETTES: &[Palette] = &[
    Palette {
        name: "Tokyo Night",
        colors: colors(
            0xbb9af7, 0x2ac3de, 0x7aa2f7, 0x9ece6a, 0x7a82ab, 0xff9e64, 0xe0af68, 0x73daca,
            0xf7768e, 0x7dcfff, 0x1d3627, 0x3d1e24,
        ),
    },
    Palette {
        name: "Catppuccin Mocha",
        colors: colors(
            0xcba6f7, 0xf9e2af, 0x89b4fa, 0xa6e3a1, 0x7f849c, 0xfab387, 0xf5c2e7, 0x94e2d5,
            0xf38ba8, 0x74c7ec, 0x24382c, 0x40242e,
        ),
    },
    Palette {
        name: "Gruvbox Dark",
        colors: colors(
            0xfb4934, 0xfabd2f, 0x8ec07c, 0xb8bb26, 0x928374, 0xd3869b, 0xfe8019, 0x83a598,
            0xfe8019, 0x83a598, 0x32361a, 0x3c1f1e,
        ),
    },
    Palette {
        name: "Nord",
        colors: colors(
            0x81a1c1, 0x8fbcbb, 0x88c0d0, 0xa3be8c, 0x6e7a91, 0xb48ead, 0xd08770, 0xebcb8b,
            0xbf616a, 0x81a1c1, 0x2f3d34, 0x432e34,
        ),
    },
    Palette {
        name: "Dracula",
        colors: colors(
            0xff79c6, 0x8be9fd, 0x50fa7b, 0xf1fa8c, 0x6272a4, 0xbd93f9, 0xffb86c, 0x66d9ef,
            0xffb86c, 0x8be9fd, 0x23382a, 0x41232d,
        ),
    },
    Palette {
        name: "One Dark",
        colors: colors(
            0xc678dd, 0xe5c07b, 0x61afef, 0x98c379, 0x7f848e, 0xd19a66, 0x56b6c2, 0xe06c75,
            0xe06c75, 0x56b6c2, 0x263828, 0x3f2428,
        ),
    },
    Palette {
        name: "Kanagawa",
        colors: colors(
            0x957fb8, 0x7aa89f, 0x7e9cd8, 0x98bb6c, 0x727169, 0xd27e99, 0xe6c384, 0x7fb4ca,
            0xe46876, 0x7fb4ca, 0x2b3328, 0x43242b,
        ),
    },
    Palette {
        name: "Rosé Pine",
        colors: colors(
            0x31748f, 0x9ccfd8, 0xebbcba, 0xf6c177, 0x6e6a86, 0xc4a7e7, 0xeb6f92, 0x9ccfd8,
            0xeb6f92, 0xc4a7e7, 0x23332f, 0x3d2433,
        ),
    },
    Palette {
        name: "Monokai",
        colors: colors(
            0xf92672, 0x66d9ef, 0xa6e22e, 0xe6db74, 0x88846f, 0xae81ff, 0xfd971f, 0x66d9ef,
            0xfd971f, 0x66d9ef, 0x2a3520, 0x45212a,
        ),
    },
    Palette {
        name: "GitHub Dark",
        colors: colors(
            0xff7b72, 0xffa657, 0xd2a8ff, 0xa5d6ff, 0x8b949e, 0x79c0ff, 0xffa657, 0x7ee787,
            0xffa657, 0xa5d6ff, 0x1b3a26, 0x452128,
        ),
    },
    Palette {
        name: "Solarized Dark",
        colors: colors(
            0x859900, 0xb58900, 0x268bd2, 0x2aa198, 0x657b83, 0xd33682, 0xcb4b16, 0x6c71c4,
            0xcb4b16, 0x2aa198, 0x0b3a2a, 0x3a1f2b,
        ),
    },
    Palette {
        name: "Off",
        colors: None,
    },
];

/// The syntax theme in use, by index into [`PALETTES`].
static PALETTE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn palette_index() -> usize {
    PALETTE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn palette() -> &'static Palette {
    PALETTES.get(palette_index()).unwrap_or(&PALETTES[0])
}

pub fn use_palette(index: usize) {
    PALETTE.store(
        index.min(PALETTES.len() - 1),
        std::sync::atomic::Ordering::Relaxed,
    );
}

pub fn palette_named(name: &str) -> Option<usize> {
    PALETTES.iter().position(|palette| palette.name == name)
}

/// Whether syntax highlighting is on (a theme other than Off).
pub fn enabled() -> bool {
    palette().colors.is_some()
}

#[derive(Clone, Copy, Debug)]
struct Quote {
    open: &'static str,
    close: &'static str,
    /// The string may continue on the next line.
    multiline: bool,
    /// A backslash escapes the next character.
    escapes: bool,
}

const fn quote(open: &'static str, close: &'static str, multiline: bool, escapes: bool) -> Quote {
    Quote {
        open,
        close,
        multiline,
        escapes,
    }
}

const DOUBLE: Quote = quote("\"", "\"", false, true);
const SINGLE: Quote = quote("'", "'", false, true);
const BACKTICK: Quote = quote("`", "`", true, true);

/// Which words are keys, colored as [`Token::Property`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keys {
    None,
    /// The line's first word, before `:` (YAML, Makefile targets).
    FirstColon,
    /// The line's first word, before `=`, and `[section]` lines (TOML, INI).
    FirstEquals,
    /// A string followed by `:` (JSON).
    StringColon,
    /// Any word followed by `: ` (CSS properties).
    AnyColon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Markup {
    None,
    Markdown,
    Html,
}

#[derive(Debug)]
pub struct Language {
    pub name: &'static str,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    constants: &'static [&'static str],
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    strings: &'static [Quote],
    /// `'` starts a character literal only when one follows (`'a'`,
    /// `'\n'`); otherwise it is a lifetime or label (Rust, C, Go, …).
    char_literals: bool,
    case_insensitive: bool,
    /// Capitalized words are types, ALL_CAPS words constants.
    capital_types: bool,
    /// Characters that start a variable: `$name`, `${…}`, `$(…)`, `@name`.
    sigils: &'static str,
    /// Starts a decorator, annotation or builtin: `@name`.
    decorator: Option<char>,
    /// `#include`-style lines (C family, shaders).
    preprocessor: bool,
    /// `#[attribute]` (Rust).
    hash_attributes: bool,
    /// `name!` is a macro (Rust).
    bang_macros: bool,
    /// `-` continues a word (CSS properties, HTML attributes).
    dashed_words: bool,
    keys: Keys,
    markup: Markup,
}

const BASE: Language = Language {
    name: "",
    keywords: &[],
    types: &[],
    constants: &[],
    line_comments: &[],
    block_comment: None,
    strings: &[DOUBLE, SINGLE],
    char_literals: false,
    case_insensitive: false,
    capital_types: false,
    sigils: "",
    decorator: None,
    preprocessor: false,
    hash_attributes: false,
    bang_macros: false,
    dashed_words: false,
    keys: Keys::None,
    markup: Markup::None,
};

const C_KEYWORDS: &[&str] = &[
    "auto",
    "break",
    "case",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "enum",
    "extern",
    "for",
    "goto",
    "if",
    "inline",
    "register",
    "restrict",
    "return",
    "sizeof",
    "static",
    "struct",
    "switch",
    "typedef",
    "union",
    "volatile",
    "while",
    "_Alignas",
    "_Alignof",
    "_Atomic",
    "_Generic",
    "_Noreturn",
    "_Static_assert",
    "_Thread_local",
];
const C_TYPES: &[&str] = &[
    "void",
    "char",
    "short",
    "int",
    "long",
    "float",
    "double",
    "signed",
    "unsigned",
    "bool",
    "_Bool",
    "size_t",
    "ssize_t",
    "ptrdiff_t",
    "intptr_t",
    "uintptr_t",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "FILE",
];

static RUST: Language = Language {
    name: "Rust",
    keywords: &[
        "as",
        "async",
        "await",
        "break",
        "const",
        "continue",
        "crate",
        "dyn",
        "else",
        "enum",
        "extern",
        "fn",
        "for",
        "if",
        "impl",
        "in",
        "let",
        "loop",
        "match",
        "mod",
        "move",
        "mut",
        "pub",
        "ref",
        "return",
        "self",
        "Self",
        "static",
        "struct",
        "super",
        "trait",
        "type",
        "unsafe",
        "use",
        "where",
        "while",
        "yield",
        "macro_rules",
        "union",
    ],
    types: &[
        "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32",
        "i64", "i128", "isize", "f32", "f64",
    ],
    constants: &["true", "false", "None", "Some", "Ok", "Err"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[quote("\"", "\"", true, true)],
    char_literals: true,
    capital_types: true,
    hash_attributes: true,
    bang_macros: true,
    ..BASE
};

static PYTHON: Language = Language {
    name: "Python",
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
        "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
        "yield", "match", "case", "self", "cls",
    ],
    types: &[
        "int",
        "float",
        "str",
        "bool",
        "bytes",
        "list",
        "dict",
        "set",
        "tuple",
        "object",
        "complex",
        "frozenset",
        "bytearray",
        "type",
    ],
    constants: &["True", "False", "None", "NotImplemented", "Ellipsis"],
    line_comments: &["#"],
    strings: &[
        quote("\"\"\"", "\"\"\"", true, true),
        quote("'''", "'''", true, true),
        DOUBLE,
        SINGLE,
    ],
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static C: Language = Language {
    name: "C",
    keywords: C_KEYWORDS,
    types: C_TYPES,
    constants: &["NULL", "true", "false"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE],
    char_literals: true,
    preprocessor: true,
    ..BASE
};

static CPP: Language = Language {
    name: "C++",
    keywords: &[
        "alignas",
        "alignof",
        "auto",
        "break",
        "case",
        "catch",
        "class",
        "concept",
        "const",
        "consteval",
        "constexpr",
        "constinit",
        "const_cast",
        "continue",
        "co_await",
        "co_return",
        "co_yield",
        "decltype",
        "default",
        "delete",
        "do",
        "dynamic_cast",
        "else",
        "enum",
        "explicit",
        "export",
        "extern",
        "final",
        "for",
        "friend",
        "goto",
        "if",
        "inline",
        "mutable",
        "namespace",
        "new",
        "noexcept",
        "operator",
        "override",
        "private",
        "protected",
        "public",
        "register",
        "reinterpret_cast",
        "requires",
        "return",
        "sizeof",
        "static",
        "static_assert",
        "static_cast",
        "struct",
        "switch",
        "template",
        "this",
        "thread_local",
        "throw",
        "try",
        "typedef",
        "typeid",
        "typename",
        "union",
        "using",
        "virtual",
        "volatile",
        "while",
    ],
    types: &[
        "void",
        "char",
        "char8_t",
        "char16_t",
        "char32_t",
        "wchar_t",
        "short",
        "int",
        "long",
        "float",
        "double",
        "signed",
        "unsigned",
        "bool",
        "size_t",
        "int8_t",
        "int16_t",
        "int32_t",
        "int64_t",
        "uint8_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "string",
        "vector",
        "map",
        "unordered_map",
        "set",
        "unique_ptr",
        "shared_ptr",
        "optional",
        "string_view",
        "array",
        "std",
    ],
    constants: &["true", "false", "nullptr", "NULL"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE],
    char_literals: true,
    capital_types: true,
    preprocessor: true,
    ..BASE
};

static CSHARP: Language = Language {
    name: "C#",
    keywords: &[
        "abstract",
        "as",
        "async",
        "await",
        "base",
        "break",
        "case",
        "catch",
        "checked",
        "class",
        "const",
        "continue",
        "default",
        "delegate",
        "do",
        "else",
        "enum",
        "event",
        "explicit",
        "extern",
        "finally",
        "fixed",
        "for",
        "foreach",
        "get",
        "goto",
        "if",
        "implicit",
        "in",
        "init",
        "interface",
        "internal",
        "is",
        "lock",
        "namespace",
        "new",
        "operator",
        "out",
        "override",
        "params",
        "partial",
        "private",
        "protected",
        "public",
        "readonly",
        "record",
        "ref",
        "return",
        "sealed",
        "set",
        "sizeof",
        "stackalloc",
        "static",
        "struct",
        "switch",
        "this",
        "throw",
        "try",
        "typeof",
        "unchecked",
        "unsafe",
        "using",
        "var",
        "virtual",
        "volatile",
        "when",
        "where",
        "while",
        "yield",
    ],
    types: &[
        "bool", "byte", "char", "decimal", "double", "dynamic", "float", "int", "long", "object",
        "sbyte", "short", "string", "uint", "ulong", "ushort", "void",
    ],
    constants: &["true", "false", "null"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[
        quote("@\"", "\"", true, false),
        quote("$\"", "\"", false, true),
        DOUBLE,
    ],
    char_literals: true,
    capital_types: true,
    preprocessor: true,
    ..BASE
};

const JS_KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "of",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

static JAVASCRIPT: Language = Language {
    name: "JavaScript",
    keywords: JS_KEYWORDS,
    types: &[
        "Array", "Object", "String", "Number", "Boolean", "Promise", "Map", "Set", "Error",
    ],
    constants: &["true", "false", "null", "undefined", "NaN", "Infinity"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE, SINGLE, BACKTICK],
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static TYPESCRIPT: Language = Language {
    name: "TypeScript",
    keywords: &[
        "abstract",
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "declare",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "get",
        "if",
        "implements",
        "import",
        "in",
        "infer",
        "instanceof",
        "interface",
        "is",
        "keyof",
        "let",
        "namespace",
        "new",
        "of",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "satisfies",
        "set",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "type",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    types: &[
        "any", "unknown", "never", "string", "number", "boolean", "bigint", "symbol", "object",
        "Array", "Record", "Partial", "Promise", "Readonly",
    ],
    ..JAVASCRIPT
};

static GO: Language = Language {
    name: "Go",
    keywords: &[
        "break",
        "case",
        "chan",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "fallthrough",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "map",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "type",
        "var",
    ],
    types: &[
        "bool",
        "byte",
        "complex64",
        "complex128",
        "error",
        "float32",
        "float64",
        "int",
        "int8",
        "int16",
        "int32",
        "int64",
        "rune",
        "string",
        "uint",
        "uint8",
        "uint16",
        "uint32",
        "uint64",
        "uintptr",
        "any",
    ],
    constants: &["true", "false", "nil", "iota"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE, quote("`", "`", true, false)],
    char_literals: true,
    capital_types: true,
    ..BASE
};

static PHP: Language = Language {
    name: "PHP",
    keywords: &[
        "abstract",
        "and",
        "as",
        "break",
        "case",
        "catch",
        "class",
        "clone",
        "const",
        "continue",
        "declare",
        "default",
        "do",
        "echo",
        "else",
        "elseif",
        "empty",
        "enum",
        "extends",
        "final",
        "finally",
        "fn",
        "for",
        "foreach",
        "function",
        "global",
        "if",
        "implements",
        "include",
        "include_once",
        "instanceof",
        "interface",
        "isset",
        "list",
        "match",
        "namespace",
        "new",
        "or",
        "print",
        "private",
        "protected",
        "public",
        "readonly",
        "require",
        "require_once",
        "return",
        "static",
        "switch",
        "throw",
        "trait",
        "try",
        "unset",
        "use",
        "var",
        "while",
        "yield",
        "php",
    ],
    types: &[
        "array", "bool", "callable", "float", "int", "iterable", "mixed", "object", "string",
        "void", "self", "parent",
    ],
    constants: &["true", "false", "null", "TRUE", "FALSE", "NULL"],
    line_comments: &["//", "#"],
    block_comment: Some(("/*", "*/")),
    strings: &[quote("\"", "\"", true, true), quote("'", "'", true, true)],
    capital_types: true,
    sigils: "$",
    ..BASE
};

static SHELL: Language = Language {
    name: "Shell",
    keywords: &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
        "esac", "function", "return", "break", "continue", "local", "export", "readonly",
        "declare", "set", "unset", "shift", "source", "exit", "exec", "eval", "trap", "select",
        "end", "begin", "switch", "not", "and", "or", "alias", "cd", "echo", "test",
    ],
    constants: &["true", "false"],
    line_comments: &["#"],
    strings: &[quote("\"", "\"", true, true), quote("'", "'", true, false)],
    sigils: "$",
    ..BASE
};

static TOML: Language = Language {
    name: "TOML",
    constants: &["true", "false", "inf", "nan"],
    line_comments: &["#"],
    strings: &[
        quote("\"\"\"", "\"\"\"", true, true),
        quote("'''", "'''", true, false),
        DOUBLE,
        quote("'", "'", false, false),
    ],
    dashed_words: true,
    keys: Keys::FirstEquals,
    ..BASE
};

static INI: Language = Language {
    name: "INI",
    line_comments: &["#", ";"],
    ..TOML
};

static YAML: Language = Language {
    name: "YAML",
    constants: &[
        "true", "false", "yes", "no", "on", "off", "null", "True", "False", "Yes", "No", "On",
        "Off", "Null", "TRUE", "FALSE", "NULL", "~",
    ],
    line_comments: &["#"],
    strings: &[DOUBLE, quote("'", "'", false, false)],
    dashed_words: true,
    keys: Keys::FirstColon,
    ..BASE
};

static JSON: Language = Language {
    name: "JSON",
    constants: &["true", "false", "null"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE],
    keys: Keys::StringColon,
    ..BASE
};

static LUA: Language = Language {
    name: "Lua",
    keywords: &[
        "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in",
        "local", "not", "or", "repeat", "return", "then", "until", "while", "self",
    ],
    constants: &["true", "false", "nil"],
    line_comments: &["--"],
    block_comment: Some(("--[[", "]]")),
    strings: &[quote("[[", "]]", true, false), DOUBLE, SINGLE],
    ..BASE
};

static HTML: Language = Language {
    name: "HTML",
    constants: &[],
    block_comment: Some(("<!--", "-->")),
    strings: &[DOUBLE, quote("'", "'", false, false)],
    dashed_words: true,
    markup: Markup::Html,
    ..BASE
};

static CSS: Language = Language {
    name: "CSS",
    keywords: &[
        "important",
        "media",
        "import",
        "keyframes",
        "font-face",
        "supports",
        "from",
        "to",
        "and",
        "not",
        "only",
        "use",
        "include",
        "mixin",
        "extend",
        "if",
        "else",
        "each",
    ],
    constants: &["inherit", "initial", "unset", "none", "auto"],
    block_comment: Some(("/*", "*/")),
    sigils: "$",
    dashed_words: true,
    keys: Keys::AnyColon,
    ..BASE
};

const SHADER_KEYWORDS: &[&str] = &[
    "attribute",
    "break",
    "case",
    "centroid",
    "const",
    "continue",
    "default",
    "discard",
    "do",
    "else",
    "flat",
    "for",
    "highp",
    "if",
    "in",
    "inout",
    "invariant",
    "layout",
    "lowp",
    "mediump",
    "noperspective",
    "out",
    "precision",
    "return",
    "smooth",
    "struct",
    "switch",
    "uniform",
    "varying",
    "while",
    "buffer",
    "shared",
    "coherent",
    "readonly",
    "writeonly",
];

static GLSL: Language = Language {
    name: "GLSL",
    keywords: SHADER_KEYWORDS,
    types: &[
        "void",
        "bool",
        "int",
        "uint",
        "float",
        "double",
        "vec2",
        "vec3",
        "vec4",
        "ivec2",
        "ivec3",
        "ivec4",
        "uvec2",
        "uvec3",
        "uvec4",
        "bvec2",
        "bvec3",
        "bvec4",
        "dvec2",
        "dvec3",
        "dvec4",
        "mat2",
        "mat3",
        "mat4",
        "mat2x2",
        "mat2x3",
        "mat2x4",
        "mat3x2",
        "mat3x3",
        "mat3x4",
        "mat4x2",
        "mat4x3",
        "mat4x4",
        "sampler2D",
        "sampler3D",
        "samplerCube",
        "sampler2DShadow",
        "sampler2DArray",
        "image2D",
        "texture2D",
        "float2",
        "float3",
        "float4",
        "float4x4",
        "half",
        "Texture2D",
        "SamplerState",
    ],
    constants: &["true", "false"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE],
    capital_types: true,
    preprocessor: true,
    ..BASE
};

static WGSL: Language = Language {
    name: "WGSL",
    keywords: &[
        "alias",
        "break",
        "case",
        "const",
        "const_assert",
        "continue",
        "continuing",
        "default",
        "diagnostic",
        "discard",
        "else",
        "enable",
        "fn",
        "for",
        "if",
        "let",
        "loop",
        "override",
        "requires",
        "return",
        "struct",
        "switch",
        "var",
        "while",
        "uniform",
        "storage",
        "workgroup",
        "private",
        "function",
        "read",
        "write",
        "read_write",
    ],
    types: &[
        "bool",
        "f16",
        "f32",
        "i32",
        "u32",
        "vec2",
        "vec3",
        "vec4",
        "vec2f",
        "vec3f",
        "vec4f",
        "vec2i",
        "vec3i",
        "vec4i",
        "vec2u",
        "vec3u",
        "vec4u",
        "mat2x2",
        "mat2x3",
        "mat2x4",
        "mat3x2",
        "mat3x3",
        "mat3x4",
        "mat4x2",
        "mat4x3",
        "mat4x4",
        "mat4x4f",
        "mat3x3f",
        "array",
        "atomic",
        "ptr",
        "sampler",
        "sampler_comparison",
        "texture_2d",
        "texture_3d",
        "texture_cube",
        "texture_storage_2d",
        "texture_depth_2d",
    ],
    constants: &["true", "false"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[DOUBLE],
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static SQL: Language = Language {
    name: "SQL",
    keywords: &[
        "add",
        "all",
        "alter",
        "and",
        "as",
        "asc",
        "begin",
        "between",
        "by",
        "cascade",
        "case",
        "check",
        "column",
        "commit",
        "constraint",
        "create",
        "cross",
        "database",
        "default",
        "delete",
        "desc",
        "distinct",
        "drop",
        "else",
        "end",
        "exists",
        "foreign",
        "from",
        "full",
        "group",
        "having",
        "if",
        "in",
        "index",
        "inner",
        "insert",
        "into",
        "is",
        "join",
        "key",
        "left",
        "like",
        "limit",
        "not",
        "offset",
        "on",
        "or",
        "order",
        "outer",
        "primary",
        "references",
        "returning",
        "right",
        "rollback",
        "select",
        "set",
        "table",
        "then",
        "transaction",
        "trigger",
        "union",
        "unique",
        "update",
        "using",
        "values",
        "view",
        "when",
        "where",
        "with",
        "replace",
        "function",
        "returns",
        "language",
    ],
    types: &[
        "int",
        "integer",
        "bigint",
        "smallint",
        "serial",
        "bigserial",
        "text",
        "varchar",
        "char",
        "boolean",
        "bool",
        "date",
        "time",
        "timestamp",
        "timestamptz",
        "real",
        "float",
        "double",
        "numeric",
        "decimal",
        "blob",
        "json",
        "jsonb",
        "uuid",
        "bytea",
    ],
    constants: &["null", "true", "false"],
    line_comments: &["--"],
    block_comment: Some(("/*", "*/")),
    strings: &[quote("'", "'", true, false), DOUBLE],
    case_insensitive: true,
    ..BASE
};

static DOCKERFILE: Language = Language {
    name: "Dockerfile",
    keywords: &[
        "FROM",
        "RUN",
        "CMD",
        "LABEL",
        "MAINTAINER",
        "EXPOSE",
        "ENV",
        "ADD",
        "COPY",
        "ENTRYPOINT",
        "VOLUME",
        "USER",
        "WORKDIR",
        "ARG",
        "ONBUILD",
        "STOPSIGNAL",
        "HEALTHCHECK",
        "SHELL",
        "AS",
    ],
    line_comments: &["#"],
    strings: &[DOUBLE, SINGLE],
    sigils: "$",
    ..BASE
};

static MAKE: Language = Language {
    name: "Makefile",
    keywords: &[
        "ifeq", "ifneq", "ifdef", "ifndef", "else", "endif", "include", "define", "endef",
        "export", "unexport", "override", "private", "vpath",
    ],
    line_comments: &["#"],
    strings: &[DOUBLE, SINGLE],
    sigils: "$",
    dashed_words: true,
    keys: Keys::FirstColon,
    ..BASE
};

static JAVA: Language = Language {
    name: "Java",
    keywords: &[
        "abstract",
        "assert",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "default",
        "do",
        "else",
        "enum",
        "extends",
        "final",
        "finally",
        "for",
        "goto",
        "if",
        "implements",
        "import",
        "instanceof",
        "interface",
        "native",
        "new",
        "package",
        "permits",
        "private",
        "protected",
        "public",
        "record",
        "return",
        "sealed",
        "static",
        "strictfp",
        "super",
        "switch",
        "synchronized",
        "this",
        "throw",
        "throws",
        "transient",
        "try",
        "var",
        "volatile",
        "while",
        "yield",
    ],
    types: &[
        "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
    ],
    constants: &["true", "false", "null"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[quote("\"\"\"", "\"\"\"", true, true), DOUBLE],
    char_literals: true,
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static KOTLIN: Language = Language {
    name: "Kotlin",
    keywords: &[
        "abstract",
        "annotation",
        "as",
        "break",
        "by",
        "catch",
        "class",
        "companion",
        "const",
        "constructor",
        "continue",
        "data",
        "do",
        "else",
        "enum",
        "external",
        "final",
        "finally",
        "for",
        "fun",
        "get",
        "if",
        "import",
        "in",
        "init",
        "inline",
        "inner",
        "interface",
        "internal",
        "is",
        "lateinit",
        "object",
        "open",
        "operator",
        "out",
        "override",
        "package",
        "private",
        "protected",
        "public",
        "reified",
        "return",
        "sealed",
        "set",
        "super",
        "suspend",
        "this",
        "throw",
        "try",
        "typealias",
        "val",
        "var",
        "vararg",
        "when",
        "where",
        "while",
    ],
    types: &[
        "Any", "Boolean", "Byte", "Char", "Double", "Float", "Int", "Long", "Nothing", "Short",
        "String", "Unit",
    ],
    constants: &["true", "false", "null"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    strings: &[quote("\"\"\"", "\"\"\"", true, false), DOUBLE],
    char_literals: true,
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static RUBY: Language = Language {
    name: "Ruby",
    keywords: &[
        "alias",
        "and",
        "begin",
        "break",
        "case",
        "class",
        "def",
        "defined?",
        "do",
        "else",
        "elsif",
        "end",
        "ensure",
        "for",
        "if",
        "in",
        "module",
        "next",
        "not",
        "or",
        "redo",
        "rescue",
        "retry",
        "return",
        "self",
        "super",
        "then",
        "undef",
        "unless",
        "until",
        "when",
        "while",
        "yield",
        "require",
        "require_relative",
        "attr_reader",
        "attr_writer",
        "attr_accessor",
        "include",
        "extend",
        "private",
        "protected",
        "public",
    ],
    constants: &["true", "false", "nil"],
    line_comments: &["#"],
    block_comment: Some(("=begin", "=end")),
    strings: &[quote("\"", "\"", true, true), quote("'", "'", true, true)],
    capital_types: true,
    sigils: "@$",
    ..BASE
};

static ZIG: Language = Language {
    name: "Zig",
    keywords: &[
        "addrspace",
        "align",
        "allowzero",
        "and",
        "anyframe",
        "asm",
        "async",
        "await",
        "break",
        "callconv",
        "catch",
        "comptime",
        "const",
        "continue",
        "defer",
        "else",
        "enum",
        "errdefer",
        "error",
        "export",
        "extern",
        "fn",
        "for",
        "if",
        "inline",
        "linksection",
        "noalias",
        "noinline",
        "nosuspend",
        "opaque",
        "or",
        "orelse",
        "packed",
        "pub",
        "resume",
        "return",
        "struct",
        "suspend",
        "switch",
        "test",
        "threadlocal",
        "try",
        "union",
        "unreachable",
        "usingnamespace",
        "var",
        "volatile",
        "while",
    ],
    types: &[
        "bool",
        "void",
        "noreturn",
        "type",
        "anyerror",
        "anytype",
        "anyopaque",
        "usize",
        "isize",
        "u8",
        "u16",
        "u32",
        "u64",
        "u128",
        "i8",
        "i16",
        "i32",
        "i64",
        "i128",
        "f16",
        "f32",
        "f64",
        "f80",
        "f128",
        "comptime_int",
        "comptime_float",
        "c_int",
        "c_uint",
        "c_long",
        "c_char",
    ],
    constants: &["true", "false", "null", "undefined"],
    line_comments: &["//"],
    strings: &[DOUBLE],
    char_literals: true,
    capital_types: true,
    decorator: Some('@'),
    ..BASE
};

static MARKDOWN: Language = Language {
    name: "Markdown",
    strings: &[],
    markup: Markup::Markdown,
    ..BASE
};

/// The language of a file, from its name, or from a `#!` first line.
pub fn detect(path: &str, first_line: Option<&str>) -> Option<&'static Language> {
    if !enabled() {
        return None;
    }
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let by_name = match name {
        "Makefile" | "makefile" | "GNUmakefile" => Some(&MAKE),
        "Dockerfile" | "Containerfile" => Some(&DOCKERFILE),
        "PKGBUILD" | ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" | ".profile"
        | ".envrc" => Some(&SHELL),
        "Gemfile" | "Rakefile" => Some(&RUBY),
        "Cargo.lock" | "Pipfile" => Some(&TOML),
        ".gitconfig" | ".editorconfig" | ".gitmodules" => Some(&INI),
        _ if name.starts_with("Dockerfile.") => Some(&DOCKERFILE),
        _ => None,
    };
    by_name
        .or_else(|| {
            let (_, extension) = name.rsplit_once('.')?;
            by_extension(&extension.to_ascii_lowercase())
        })
        .or_else(|| shebang(first_line?))
}

fn by_extension(extension: &str) -> Option<&'static Language> {
    Some(match extension {
        "md" | "markdown" | "mdx" => &MARKDOWN,
        "py" | "pyi" | "pyw" => &PYTHON,
        "rs" => &RUST,
        "c" | "h" => &C,
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "ipp" | "ino" => &CPP,
        "cs" => &CSHARP,
        "js" | "mjs" | "cjs" | "jsx" => &JAVASCRIPT,
        "ts" | "tsx" | "mts" | "cts" => &TYPESCRIPT,
        "go" => &GO,
        "php" | "phtml" => &PHP,
        "sh" | "bash" | "zsh" | "fish" | "ksh" => &SHELL,
        "toml" => &TOML,
        "ini" | "cfg" | "conf" | "desktop" | "service" => &INI,
        "yaml" | "yml" => &YAML,
        "json" | "jsonc" | "json5" => &JSON,
        "lua" => &LUA,
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "svelte" => &HTML,
        "css" | "scss" | "less" => &CSS,
        "glsl" | "vert" | "frag" | "comp" | "geom" | "tesc" | "tese" | "hlsl" => &GLSL,
        "wgsl" => &WGSL,
        "sql" => &SQL,
        "dockerfile" => &DOCKERFILE,
        "mk" | "mak" => &MAKE,
        "java" => &JAVA,
        "kt" | "kts" => &KOTLIN,
        "rb" | "rake" | "gemspec" => &RUBY,
        "zig" => &ZIG,
        _ => return None,
    })
}

/// A Markdown fence's language: ```` ```rust ```` or ```` ```py ````.
fn by_name(name: &str) -> Option<&'static Language> {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "rust" => Some(&RUST),
        "python" | "python3" => Some(&PYTHON),
        "c++" | "cplusplus" => Some(&CPP),
        "csharp" | "c#" => Some(&CSHARP),
        "javascript" | "node" => Some(&JAVASCRIPT),
        "typescript" => Some(&TYPESCRIPT),
        "golang" => Some(&GO),
        "shell" | "console" | "shellsession" => Some(&SHELL),
        "lua" | "luau" => Some(&LUA),
        "docker" => Some(&DOCKERFILE),
        "make" | "makefile" => Some(&MAKE),
        "kotlin" => Some(&KOTLIN),
        "ruby" => Some(&RUBY),
        "postgres" | "postgresql" | "mysql" | "sqlite" => Some(&SQL),
        _ => by_extension(&name),
    }
}

fn shebang(line: &str) -> Option<&'static Language> {
    let command = line.strip_prefix("#!")?.trim();
    let mut words = command.split_whitespace();
    let mut program = words.next()?.rsplit('/').next()?;
    if program == "env" {
        program = words.find(|word| !word.starts_with('-'))?;
    }
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    match program {
        "sh" | "bash" | "zsh" | "fish" | "ksh" | "dash" => Some(&SHELL),
        "python" => Some(&PYTHON),
        "node" | "deno" | "bun" => Some(&JAVASCRIPT),
        "ruby" => Some(&RUBY),
        "php" => Some(&PHP),
        "lua" | "luajit" => Some(&LUA),
        _ => None,
    }
}

/// What is still open at the end of a line.
#[derive(Clone, Debug, Default)]
pub struct State {
    open: Open,
    /// Inside an HTML tag, between `<name` and `>`.
    in_tag: bool,
    fence: Option<Fence>,
}

#[derive(Clone, Copy, Debug, Default)]
enum Open {
    #[default]
    Nothing,
    Comment(&'static str),
    String {
        close: &'static str,
        escapes: bool,
    },
}

/// An open Markdown code fence and its own highlighting.
#[derive(Clone, Debug)]
struct Fence {
    marker: String,
    inner: Option<(&'static Language, Box<State>)>,
}

/// Colors line after line of one file.
#[derive(Clone, Debug)]
pub struct Highlighter {
    language: &'static Language,
    state: State,
}

impl Highlighter {
    pub fn new(language: &'static Language) -> Self {
        Self {
            language,
            state: State::default(),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn set_state(&mut self, state: State) {
        self.state = state;
    }

    /// The colored stretches of `line`, by byte range, in order.
    pub fn tokens(&mut self, line: &str) -> Vec<(Range<usize>, Token)> {
        let mut out = Vec::new();
        match self.language.markup {
            Markup::Markdown => markdown(&mut self.state, line, &mut out),
            _ => lex(self.language, &mut self.state, line, 0, &mut out),
        }
        out
    }

    /// `line` as spans: `base` everywhere, patched with each token's color.
    pub fn spans(&mut self, line: &str, base: Style) -> Vec<Span<'static>> {
        let tokens = self.tokens(line);
        spans(line, &tokens, base)
    }
}

/// `line` cut into spans at the tokens' edges.
pub fn spans(line: &str, tokens: &[(Range<usize>, Token)], base: Style) -> Vec<Span<'static>> {
    let mut result = Vec::with_capacity(tokens.len() * 2 + 1);
    let mut at = 0;
    for (range, token) in tokens {
        if range.start > at {
            result.push(Span::styled(line[at..range.start].to_owned(), base));
        }
        if range.end > range.start {
            result.push(Span::styled(
                line[range.clone()].to_owned(),
                base.patch(token.style()),
            ));
        }
        at = range.end;
    }
    if at < line.len() {
        result.push(Span::styled(line[at..].to_owned(), base));
    }
    result
}

/// The token covering each character of `line`, for callers that style
/// cell by cell.
pub fn char_tokens(line: &str, tokens: &[(Range<usize>, Token)]) -> Vec<Option<Token>> {
    let mut result = Vec::with_capacity(line.len());
    let mut tokens = tokens.iter().peekable();
    for (index, _) in line.char_indices() {
        while tokens.peek().is_some_and(|(range, _)| range.end <= index) {
            tokens.next();
        }
        result.push(
            tokens
                .peek()
                .filter(|(range, _)| range.start <= index)
                .map(|(_, token)| *token),
        );
    }
    result
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_word(c: char, dashed: bool) -> bool {
    c.is_alphanumeric() || c == '_' || (dashed && c == '-')
}

fn char_at(text: &str, at: usize) -> Option<char> {
    text.get(at..)?.chars().next()
}

fn char_before(text: &str, at: usize) -> Option<char> {
    text.get(..at)?.chars().next_back()
}

/// The next character after `at` that is not a space or tab.
fn next_visible(text: &str, at: usize) -> Option<char> {
    text.get(at..)?.chars().find(|c| *c != ' ' && *c != '\t')
}

/// Where a string that started before `from` ends (after its closing
/// quote), if it ends on this line.
fn string_end(text: &str, from: usize, close: &str, escapes: bool) -> Option<usize> {
    let mut at = from;
    while at < text.len() {
        let rest = &text[at..];
        if escapes && rest.starts_with('\\') {
            at += 1;
            at += char_at(text, at).map_or(0, char::len_utf8);
            continue;
        }
        if rest.starts_with(close) {
            return Some(at + close.len());
        }
        at += rest.chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// The end of a character literal at `at` (`'a'`, `'\n'`, `'\u{1F600}'`),
/// or `None` for a lifetime or label like `'a` or `'outer:`.
fn char_literal_end(text: &str, at: usize) -> Option<usize> {
    let rest = &text[at + 1..];
    if rest.starts_with('\\') {
        return string_end(text, at + 1, "'", true);
    }
    let c = rest.chars().next()?;
    rest[c.len_utf8()..]
        .starts_with('\'')
        .then(|| at + 1 + c.len_utf8() + 1)
}

fn word_token(language: &Language, word: &str) -> Option<Token> {
    let has = |list: &[&str]| {
        if language.case_insensitive {
            list.iter().any(|item| item.eq_ignore_ascii_case(word))
        } else {
            list.contains(&word)
        }
    };
    if has(language.keywords) {
        Some(Token::Keyword)
    } else if has(language.constants) {
        Some(Token::Constant)
    } else if has(language.types) {
        Some(Token::Type)
    } else {
        None
    }
}

/// What a definition keyword names: `fn name`, `class Name`.
fn defined(keyword: &str) -> Option<Token> {
    match keyword {
        "fn" | "def" | "func" | "function" | "fun" => Some(Token::Function),
        "struct" | "class" | "enum" | "trait" | "interface" | "union" | "record" | "type"
        | "typealias" | "module" => Some(Token::Type),
        _ => None,
    }
}

/// Scan `text` from `start`, pushing tokens and updating `state`.
fn lex(
    language: &Language,
    state: &mut State,
    text: &str,
    start: usize,
    out: &mut Vec<(Range<usize>, Token)>,
) {
    let len = text.len();
    let mut i = start;
    // Finish what the previous line left open.
    match state.open {
        Open::Nothing => {}
        Open::Comment(close) => match text[i..].find(close) {
            Some(end) => {
                let end = i + end + close.len();
                out.push((i..end, Token::Comment));
                i = end;
                state.open = Open::Nothing;
            }
            None => {
                out.push((i..len, Token::Comment));
                return;
            }
        },
        Open::String { close, escapes } => match string_end(text, i, close, escapes) {
            Some(end) => {
                out.push((i..end, Token::String));
                i = end;
                state.open = Open::Nothing;
            }
            None => {
                out.push((i..len, Token::String));
                return;
            }
        },
    }
    let first_visible = text
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(len, |(index, _)| index);
    // Whether no word has been seen yet on this line (for keys).
    let mut first_word = true;
    // The keyword just before, which may name what follows (`fn name`).
    let mut introducer: Option<&str> = None;
    if language.keys == Keys::FirstEquals && text[first_visible..].starts_with('[') {
        let end = text[first_visible..]
            .rfind(']')
            .map_or(len, |end| first_visible + end + 1);
        out.push((first_visible..end, Token::Type));
        i = i.max(end);
    }
    while i < len {
        let rest = &text[i..];
        let Some(c) = rest.chars().next() else {
            break;
        };
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if language.markup == Markup::Html
            && !state.in_tag
            && let Some(end) = html_text(language, state, text, i, out)
        {
            i = end;
            continue;
        }
        if language.markup == Markup::Html && state.in_tag && (c == '>' || rest.starts_with("/>")) {
            let end = i + if c == '>' { 1 } else { 2 };
            out.push((i..end, Token::Tag));
            state.in_tag = false;
            i = end;
            continue;
        }
        // Comments: block first, as Lua's `--[[` starts with `--`.
        if let Some((open, close)) = language.block_comment
            && rest.starts_with(open)
            && (language.name != "Ruby" || i == 0)
        {
            match text[i + open.len()..].find(close) {
                Some(end) => {
                    let end = i + open.len() + end + close.len();
                    out.push((i..end, Token::Comment));
                    i = end;
                    continue;
                }
                None => {
                    out.push((i..len, Token::Comment));
                    state.open = Open::Comment(close);
                    return;
                }
            }
        }
        if language.line_comments.iter().any(|marker| {
            rest.starts_with(marker)
                && (*marker != "#"
                    || char_before(text, i)
                        .is_none_or(|before| before.is_whitespace() || "([{;,|&".contains(before)))
        }) {
            out.push((i..len, Token::Comment));
            return;
        }
        // Rust attributes and C preprocessor lines.
        if language.hash_attributes && (rest.starts_with("#[") || rest.starts_with("#![")) {
            let mut depth = 0;
            let mut end = len;
            for (offset, ch) in rest.char_indices() {
                match ch {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i + offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            out.push((i..end, Token::Macro));
            i = end;
            continue;
        }
        if language.preprocessor && c == '#' && i == first_visible {
            let mut end = i + 1;
            end += text[end..].len() - text[end..].trim_start().len();
            let word_start = end;
            end += text[end..]
                .find(|c: char| !is_word(c, false))
                .unwrap_or(len - end);
            out.push((i..end, Token::Macro));
            if &text[word_start..end] == "include" {
                let after = end + (text[end..].len() - text[end..].trim_start().len());
                if text[after..].starts_with('<')
                    && let Some(close) = text[after..].find('>')
                {
                    out.push((after..after + close + 1, Token::String));
                    end = after + close + 1;
                }
            }
            i = end;
            continue;
        }
        // Character literals, or lifetimes and labels: 'a', 'a, 'outer
        if c == '\'' && language.char_literals {
            match char_literal_end(text, i) {
                Some(end) => {
                    out.push((i..end, Token::String));
                    i = end;
                }
                None => {
                    let end = i
                        + 1
                        + rest[1..]
                            .find(|c: char| !is_word(c, false))
                            .unwrap_or(rest.len() - 1);
                    out.push((i..end, Token::Type));
                    i = end;
                }
            }
            continue;
        }
        // Strings.
        if let Some(quote) = language
            .strings
            .iter()
            .find(|quote| rest.starts_with(quote.open))
        {
            if language.markup == Markup::Html && !state.in_tag {
                i += c.len_utf8();
                continue;
            }
            let from = i + quote.open.len();
            match string_end(text, from, quote.close, quote.escapes) {
                Some(end) => {
                    let token = if language.keys == Keys::StringColon
                        && next_visible(text, end) == Some(':')
                    {
                        Token::Property
                    } else {
                        Token::String
                    };
                    out.push((i..end, token));
                    first_word = false;
                    i = end;
                    continue;
                }
                None => {
                    out.push((i..len, Token::String));
                    if quote.multiline {
                        state.open = Open::String {
                            close: quote.close,
                            escapes: quote.escapes,
                        };
                    }
                    return;
                }
            }
        }
        // Numbers, but not the digits inside a word like `vec3`.
        if c.is_ascii_digit() || (c == '#' && language.keys == Keys::AnyColon) {
            let mut end = i + 1;
            let bytes = text.as_bytes();
            while end < len {
                let b = bytes[end];
                let part = b.is_ascii_alphanumeric()
                    || b == b'_'
                    || (b == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit))
                    // An exponent's sign: 1e-9
                    || ((b == b'+' || b == b'-')
                        && matches!(bytes[end - 1], b'e' | b'E')
                        && !text[i..end].starts_with("0x"));
                if !part {
                    break;
                }
                end += 1;
            }
            if c != '#' || end > i + 1 {
                out.push((i..end, Token::Number));
            }
            first_word = false;
            i = end;
            continue;
        }
        // Variables: $name, ${name}, $(name), $1, $@, @name
        if language.sigils.contains(c) {
            let after = i + c.len_utf8();
            let end = match char_at(text, after) {
                Some(open @ ('{' | '(')) => {
                    let close = if open == '{' { '}' } else { ')' };
                    text[after..].find(close).map_or(len, |end| after + end + 1)
                }
                Some(next) if is_word_start(next) || (c == '@' && next == '@') => {
                    after
                        + next.len_utf8()
                        + text[after + next.len_utf8()..]
                            .find(|c: char| !is_word(c, false))
                            .unwrap_or(len - after - next.len_utf8())
                }
                Some(next) if c == '$' && (next.is_ascii_digit() || "?@#*!$-".contains(next)) => {
                    after + 1
                }
                _ => after,
            };
            if end > after {
                out.push((i..end, Token::Variable));
                first_word = false;
                i = end;
                continue;
            }
        }
        // Decorators, annotations, builtins: @name
        if language.decorator == Some(c) && char_at(text, i + 1).is_some_and(is_word_start) {
            let end = i
                + 1
                + rest[1..]
                    .find(|c: char| !is_word(c, false) && c != '.')
                    .unwrap_or(rest.len() - 1);
            out.push((i..end, Token::Macro));
            i = end;
            continue;
        }
        // Words.
        if is_word_start(c) {
            let end = i + rest
                .find(|ch: char| !is_word(ch, language.dashed_words))
                .unwrap_or(rest.len());
            let word = &text[i..end];
            let next = next_visible(text, end);
            let after = text[end..].trim_start_matches([' ', '\t']);
            let key = match language.keys {
                Keys::FirstColon => first_word && next == Some(':') && !after.starts_with("::"),
                Keys::FirstEquals => first_word && next == Some('='),
                Keys::AnyColon => {
                    next == Some(':') && after[1..].chars().next().is_none_or(|c| c.is_whitespace())
                }
                Keys::None | Keys::StringColon => false,
            };
            let token = if key {
                Some(Token::Property)
            } else if language.markup == Markup::Html {
                state.in_tag.then_some(Token::Property)
            } else if let Some(token) = word_token(language, word) {
                Some(token)
            } else if let Some(previous) = introducer
                && let Some(token) = defined(previous)
            {
                Some(token)
            } else if language.bang_macros
                && rest[word.len()..].starts_with('!')
                && !rest[word.len()..].starts_with("!=")
            {
                out.push((i..end + 1, Token::Macro));
                i = end + 1;
                first_word = false;
                continue;
            } else if next == Some('(') {
                Some(Token::Function)
            } else if language.capital_types && word.starts_with(|c: char| c.is_uppercase()) {
                if word.len() > 1 && word.chars().all(|c| !c.is_lowercase()) {
                    Some(Token::Constant)
                } else {
                    Some(Token::Type)
                }
            } else {
                None
            };
            if let Some(token) = token {
                out.push((i..end, token));
            }
            introducer = (token == Some(Token::Keyword)).then_some(word);
            first_word = false;
            i = end;
            continue;
        }
        // A YAML list item keeps the word after `- ` first.
        if !(c == '-' && first_word) {
            first_word = false;
        }
        i += c.len_utf8();
    }
}

/// HTML outside a tag: text and `&entities;` up to the next `<`, which
/// opens a tag. Returns where to go on, or `None` at a comment.
fn html_text(
    language: &Language,
    state: &mut State,
    text: &str,
    i: usize,
    out: &mut Vec<(Range<usize>, Token)>,
) -> Option<usize> {
    let rest = &text[i..];
    if language
        .block_comment
        .is_some_and(|(open, _)| rest.starts_with(open))
    {
        return None;
    }
    if rest.starts_with('<') {
        let mut end = i + 1;
        if matches!(char_at(text, end), Some('/' | '!' | '?')) {
            end += 1;
        }
        end += text[end..]
            .find(|c: char| !(is_word(c, true) || c == ':' || c == '.'))
            .unwrap_or(text.len() - end);
        out.push((i..end, Token::Tag));
        state.in_tag = true;
        return Some(end);
    }
    if rest.starts_with('&')
        && let Some(semi) = rest.find(';')
        && semi > 1
        && rest[1..semi]
            .chars()
            .all(|c| c.is_alphanumeric() || c == '#')
    {
        out.push((i..i + semi + 1, Token::Constant));
        return Some(i + semi + 1);
    }
    let end = rest[1..]
        .find(['<', '&'])
        .map_or(text.len(), |end| i + 1 + end);
    Some(end)
}

/// Markdown: headings, quotes, list markers, fenced code (colored in its
/// own language), and inline code, bold, italics and links.
fn markdown(state: &mut State, text: &str, out: &mut Vec<(Range<usize>, Token)>) {
    let trimmed = text.trim_start();
    let indent = text.len() - trimmed.len();
    if let Some(fence) = &mut state.fence {
        if trimmed.starts_with(fence.marker.as_str())
            && trimmed[fence.marker.len()..].trim().is_empty()
        {
            out.push((indent..text.len(), Token::Comment));
            state.fence = None;
            return;
        }
        match &mut fence.inner {
            Some((language, inner)) => match language.markup {
                Markup::Markdown => out.push((0..text.len(), Token::String)),
                _ => lex(language, inner, text, 0, out),
            },
            None => out.push((0..text.len(), Token::String)),
        }
        return;
    }
    for marker in ["```", "~~~"] {
        if trimmed.starts_with(marker) {
            let run = trimmed.len()
                - trimmed
                    .trim_start_matches(marker.as_bytes()[0] as char)
                    .len();
            let info = trimmed[run..].trim();
            let name = info.split([' ', ',', '{']).next().unwrap_or("");
            state.fence = Some(Fence {
                marker: trimmed[..run].to_owned(),
                inner: by_name(name).map(|language| (language, Box::default())),
            });
            out.push((indent..text.len(), Token::Comment));
            return;
        }
    }
    if trimmed.starts_with('#') {
        let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
        if hashes <= 6 && (trimmed[hashes..].starts_with([' ', '\t']) || trimmed.len() == hashes) {
            out.push((indent..text.len(), Token::Heading));
            return;
        }
    }
    if trimmed.starts_with('>') {
        out.push((indent..text.len(), Token::Comment));
        return;
    }
    if !trimmed.is_empty()
        && trimmed.len() >= 3
        && trimmed
            .chars()
            .all(|c| c == '-' || c == '*' || c == '_' || c == ' ')
        && trimmed
            .chars()
            .filter(|c| *c != ' ')
            .collect::<String>()
            .len()
            >= 3
    {
        out.push((indent..text.len(), Token::Comment));
        return;
    }
    let mut i = indent;
    // List markers: -, *, +, 1., 1), and task boxes.
    let marker = if trimmed.starts_with(['-', '*', '+']) && trimmed[1..].starts_with(' ') {
        Some(1)
    } else {
        let digits = trimmed.len()
            - trimmed
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        (digits > 0
            && trimmed[digits..].starts_with(['.', ')'])
            && trimmed[digits + 1..].starts_with(' '))
        .then_some(digits + 1)
    };
    if let Some(marker) = marker {
        let mut end = i + marker;
        let after = &text[end..];
        for box_ in [" [ ]", " [x]", " [X]"] {
            if after.starts_with(box_) {
                end += box_.len();
            }
        }
        out.push((i..end, Token::Punctuation));
        i = end;
    }
    inline_markdown(text, i, out);
}

fn inline_markdown(text: &str, mut i: usize, out: &mut Vec<(Range<usize>, Token)>) {
    let len = text.len();
    while i < len {
        let rest = &text[i..];
        if rest.starts_with('\\') {
            i += 1 + char_at(text, i + 1).map_or(0, char::len_utf8);
            continue;
        }
        if rest.starts_with('`') {
            let run = rest.len() - rest.trim_start_matches('`').len();
            let ticks = &rest[..run];
            if let Some(close) = rest[run..].find(ticks) {
                let end = i + run + close + run;
                out.push((i..end, Token::String));
                i = end;
                continue;
            }
            i += run;
            continue;
        }
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(len, |end| i + end + 3);
            out.push((i..end, Token::Comment));
            i = end;
            continue;
        }
        if (rest.starts_with("**") || rest.starts_with("__"))
            && let Some(close) = rest[2..].find(&rest[..2])
            && close > 0
        {
            let end = i + 2 + close + 2;
            out.push((i..end, Token::Bold));
            i = end;
            continue;
        }
        if (rest.starts_with('*') || rest.starts_with('_'))
            && !rest[1..].starts_with([' ', '*', '_'])
            && char_before(text, i).is_none_or(|c| !c.is_alphanumeric())
            && let Some(close) = rest[1..].find(&rest[..1])
            && close > 0
            && !rest[..1 + close].ends_with(' ')
        {
            let end = i + 1 + close + 1;
            out.push((i..end, Token::Italic));
            i = end;
            continue;
        }
        if rest.starts_with('[') || rest.starts_with("![") {
            let open = if rest.starts_with('!') { 2 } else { 1 };
            if let Some(close) = rest.find("](")
                && let Some(paren) = rest[close..].find(')')
            {
                let label_end = i + close + 1;
                let end = i + close + paren + 1;
                out.push((i..i + open, Token::Punctuation));
                out.push((i + open..label_end - 1, Token::Link));
                out.push((label_end..end, Token::Comment));
                i = end;
                continue;
            }
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colored(language: &'static Language, lines: &[&str]) -> Vec<Vec<(String, Token)>> {
        let mut highlighter = Highlighter::new(language);
        lines
            .iter()
            .map(|line| {
                highlighter
                    .tokens(line)
                    .into_iter()
                    .map(|(range, token)| (line[range].to_owned(), token))
                    .collect()
            })
            .collect()
    }

    fn has(tokens: &[(String, Token)], text: &str, token: Token) -> bool {
        tokens.iter().any(|(t, k)| t == text && *k == token)
    }

    #[test]
    fn detects_languages() {
        assert_eq!(detect("src/main.rs", None).unwrap().name, "Rust");
        assert_eq!(detect("a/b/Makefile", None).unwrap().name, "Makefile");
        assert_eq!(detect("README.MD", None).unwrap().name, "Markdown");
        assert_eq!(detect("x/Dockerfile.dev", None).unwrap().name, "Dockerfile");
        assert_eq!(
            detect("bin/run", Some("#!/usr/bin/env python3"))
                .unwrap()
                .name,
            "Python"
        );
        assert_eq!(
            detect("bin/run", Some("#!/bin/bash")).unwrap().name,
            "Shell"
        );
        assert!(detect("LICENSE", None).is_none());
    }

    #[test]
    fn colors_rust() {
        let lines = colored(
            &RUST,
            &[
                "#[derive(Debug)]",
                "pub fn main<'a>(x: &'a str) -> Option<u8> { let c = '\\n'; println!(\"hi {x}\"); // done",
                "/* open",
                "still */ let MAX = 0x1F;",
            ],
        );
        assert!(has(&lines[0], "#[derive(Debug)]", Token::Macro));
        assert!(has(&lines[1], "pub", Token::Keyword));
        assert!(has(&lines[1], "main", Token::Function));
        assert!(has(&lines[1], "'a", Token::Type));
        assert!(has(&lines[1], "Option", Token::Type));
        assert!(has(&lines[1], "u8", Token::Type));
        assert!(has(&lines[1], "'\\n'", Token::String));
        assert!(has(&lines[1], "println!", Token::Macro));
        assert!(has(&lines[1], "\"hi {x}\"", Token::String));
        assert!(has(&lines[1], "// done", Token::Comment));
        assert!(has(&lines[2], "/* open", Token::Comment));
        assert!(has(&lines[3], "still */", Token::Comment));
        assert!(has(&lines[3], "MAX", Token::Constant));
        assert!(has(&lines[3], "0x1F", Token::Number));
    }

    #[test]
    fn carries_python_triple_quotes() {
        let lines = colored(
            &PYTHON,
            &["x = \"\"\"doc", "more", "end\"\"\" # c", "@dataclass"],
        );
        assert!(has(&lines[0], "\"\"\"doc", Token::String));
        assert!(has(&lines[1], "more", Token::String));
        assert!(has(&lines[2], "end\"\"\"", Token::String));
        assert!(has(&lines[2], "# c", Token::Comment));
        assert!(has(&lines[3], "@dataclass", Token::Macro));
    }

    #[test]
    fn colors_keys_and_variables() {
        let yaml = colored(&YAML, &["- name: build # x", "  run: echo \"$HOME\""]);
        assert!(has(&yaml[0], "name", Token::Property));
        assert!(has(&yaml[0], "# x", Token::Comment));
        assert!(has(&yaml[1], "run", Token::Property));
        let toml = colored(&TOML, &["[package]", "edition = \"2024\""]);
        assert!(has(&toml[0], "[package]", Token::Type));
        assert!(has(&toml[1], "edition", Token::Property));
        let json = colored(&JSON, &["{\"a\": \"b\", \"n\": 1}"]);
        assert!(has(&json[0], "\"a\"", Token::Property));
        assert!(has(&json[0], "\"b\"", Token::String));
        let shell = colored(&SHELL, &["if [ -n \"${X}\" ]; then echo $1 ${#a}; fi"]);
        assert!(has(&shell[0], "if", Token::Keyword));
        assert!(has(&shell[0], "${#a}", Token::Variable));
        assert!(has(&shell[0], "$1", Token::Variable));
        let sql = colored(&SQL, &["SELECT id FROM t -- note"]);
        assert!(has(&sql[0], "SELECT", Token::Keyword));
        assert!(has(&sql[0], "-- note", Token::Comment));
    }

    #[test]
    fn colors_html_and_markdown() {
        let html = colored(&HTML, &["<a href=\"x\">don't</a> &amp; <!-- c -->"]);
        assert!(has(&html[0], "<a", Token::Tag));
        assert!(has(&html[0], "href", Token::Property));
        assert!(has(&html[0], "\"x\"", Token::String));
        assert!(has(&html[0], "&amp;", Token::Constant));
        assert!(has(&html[0], "<!-- c -->", Token::Comment));
        assert!(!html[0].iter().any(|(t, _)| t.contains("don")));
        let md = colored(
            &MARKDOWN,
            &[
                "# Title",
                "- item with `code` and **bold**",
                "```rust",
                "let x = 1;",
                "```",
                "see [docs](http://x)",
            ],
        );
        assert!(has(&md[0], "# Title", Token::Heading));
        assert!(has(&md[1], "-", Token::Punctuation));
        assert!(has(&md[1], "`code`", Token::String));
        assert!(has(&md[1], "**bold**", Token::Bold));
        assert!(has(&md[3], "let", Token::Keyword));
        assert!(has(&md[3], "1", Token::Number));
        assert!(has(&md[5], "docs", Token::Link));
    }

    #[test]
    fn colors_diff_hunks_by_file() {
        let diff = [
            "diff --git a/src/x.rs b/src/x.rs",
            "--- a/src/x.rs",
            "+++ b/src/x.rs",
            "@@ -1,2 +1,2 @@",
            " fn keep() {}",
            "-let old = 1;",
            "+let new = \"s\";",
            "diff --git a/q.sql b/q.sql",
            "@@ -1 +1 @@",
            "--- removed comment",
        ];
        let lines = crate::git::diff_lines(diff, 40);
        let style_of = |row: usize, text: &str| {
            lines[row]
                .spans
                .iter()
                .find(|span| span.content == text)
                .map(|span| span.style)
        };
        let keyword = Token::Keyword.style().fg;
        assert_eq!(style_of(4, "fn").and_then(|s| s.fg), keyword);
        assert_eq!(
            style_of(5, "let").and_then(|s| s.bg),
            palette().diff_backgrounds().map(|(_, removed)| removed)
        );
        assert_eq!(
            style_of(6, "\"s\"").and_then(|s| s.fg),
            Token::String.style().fg
        );
        // A removed SQL comment, not a file header.
        let last = lines.last().unwrap();
        assert!(
            last.spans
                .iter()
                .any(|span| span.style.fg == Token::Comment.style().fg)
        );
    }

    #[test]
    fn spans_cover_the_line() {
        let line = "let x = \"é\"; // ü";
        let mut highlighter = Highlighter::new(&RUST);
        let spans = highlighter.spans(line, Style::new());
        let joined: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(joined, line);
        let tokens = Highlighter::new(&RUST).tokens(line);
        assert_eq!(char_tokens(line, &tokens).len(), line.chars().count());
    }
}
