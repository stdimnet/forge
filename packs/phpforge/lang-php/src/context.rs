//! Context-aware basic completion: what is valid at the caret when nothing (or only a plain
//! word) has been typed. php-lsp answers member access, `$variables` and names with a prefix;
//! this module adds what depends on where the caret is:
//!
//! - in a function or method body: the local variables and parameters, `$this` and the
//!   statement or expression keywords;
//! - in a class body: modifiers and member keywords, plus the methods of parents and
//!   interfaces that can be overridden or implemented (inserted as a stub);
//! - at file level: `namespace`, `use`, `class`, … next to the statement keywords.
//!
//! The position is found with a token scan of the text before the caret, so it also works
//! while the file does not parse. Offsets are bytes.

use serde::{Deserialize, Serialize};

use crate::complete::{PhpCompletion, PhpCompletionItem, PhpCompletionKind};
use crate::generate::{self, MethodTarget};
use crate::index::ProjectIndex;
use crate::model::{short_name, FileIndex, SymbolKind, Visibility};

/// Where the caret is; the editor uses it to drop the server's items that do not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PhpContext {
    /// Start of a statement outside functions and classes: declarations and statements.
    File,
    /// Start of a statement in a function, method or block.
    Statement,
    /// Inside an expression (`$x = |`, `foo(|`, `return |`).
    Expression,
    /// Start of a member declaration in a class body: modifiers and member keywords.
    ClassBody,
    /// A member declaration after its modifiers (`public |`): a type may follow as well.
    ClassMember,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok<'a> {
    /// An identifier or keyword, possibly qualified (`App\Models\User`).
    Word(&'a str),
    /// `$name`.
    Var(&'a str),
    /// A string, number or heredoc.
    Literal,
    Punct(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Class(SymbolKind),
    Function,
    /// `namespace App { … }`: still file level.
    Namespace,
    /// `if`, `foreach`, `try`, … and any other braces.
    Block,
    /// The arms of a `match`.
    Match,
    Paren,
    Bracket,
}

#[derive(Debug)]
struct Frame {
    kind: FrameKind,
    /// Function: its parameters, `use` variables and locals so far.
    vars: Vec<String>,
    /// Function: declared `static`.
    is_static: bool,
    /// Block: the keyword it belongs to (`if`, `try`, …).
    head: String,
}

impl Frame {
    fn new(kind: FrameKind) -> Self {
        Frame {
            kind,
            vars: Vec::new(),
            is_static: false,
            head: String::new(),
        }
    }

    fn is_brace(&self) -> bool {
        !matches!(self.kind, FrameKind::Paren | FrameKind::Bracket)
    }
}

/// The state of the scan at the caret.
#[derive(Debug, Default)]
struct Scan<'a> {
    stack: Vec<Frame>,
    file_vars: Vec<String>,
    /// Tokens since the last `;`, `{` or `}`.
    stmt: Vec<Tok<'a>>,
    prev: Option<Tok<'a>>,
    /// Keyword of the block closed by the `}` right before the caret.
    closed: Option<String>,
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn lower_eq(word: &str, keyword: &str) -> bool {
    word.eq_ignore_ascii_case(keyword)
}

fn is_any(word: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|k| lower_eq(word, k))
}

/// Tokens of `src[..end]`; `None` when `end` is inside a string, comment, heredoc, attribute
/// or outside `<?php … ?>`.
fn tokens(src: &str, end: usize) -> Option<Vec<Tok<'_>>> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut php = false;
    while i < end {
        if !php {
            let open = src[i..end].find("<?")?;
            i += open + 2;
            if src[i..].starts_with("php") {
                i += 3;
            } else if src[i..].starts_with('=') {
                i += 1;
            }
            if i > end {
                return None;
            }
            php = true;
            continue;
        }
        let c = b[i];
        let rest = &src[i..end];
        match c {
            _ if c.is_ascii_whitespace() => i += 1,
            b'?' if rest.starts_with("?>") => {
                out.push(Tok::Punct(";"));
                php = false;
                i += 2;
            }
            b'/' if rest.starts_with("//") => i += line_comment(rest)?,
            b'#' if !rest.starts_with("#[") => i += line_comment(rest)?,
            b'/' if rest.starts_with("/*") => i += rest[2..].find("*/")? + 4,
            b'#' => i += attribute(rest)?,
            b'\'' | b'"' | b'`' => {
                i += quoted(rest, c)?;
                out.push(Tok::Literal);
            }
            b'<' if rest.starts_with("<<<") => {
                i += heredoc(rest)?;
                out.push(Tok::Literal);
            }
            b'$' if rest.len() > 1 && is_ident_start(b[i + 1]) => {
                let len = 1 + rest.as_bytes()[1..]
                    .iter()
                    .take_while(|c| is_ident(**c))
                    .count();
                out.push(Tok::Var(&rest[..len]));
                i += len;
            }
            _ if is_ident_start(c) || c == b'\\' => {
                let len = rest
                    .bytes()
                    .take_while(|c| is_ident(*c) || *c == b'\\')
                    .count();
                out.push(Tok::Word(&rest[..len]));
                i += len;
            }
            _ if c.is_ascii_digit() => {
                i += rest
                    .bytes()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == b'.' || *c == b'_')
                    .count();
                out.push(Tok::Literal);
            }
            _ => {
                let len = ["?->", "->", "::", "=>"]
                    .iter()
                    .find(|p| rest.starts_with(**p))
                    .map_or(1, |p| p.len());
                out.push(Tok::Punct(&rest[..len]));
                i += len;
            }
        }
    }
    php.then_some(out)
}

/// Length of a `//` or `#` comment including its line break; `None` when it does not end.
fn line_comment(rest: &str) -> Option<usize> {
    let line = rest.find('\n')?;
    // `?>` ends the comment (and PHP) as well.
    Some(rest[..line].find("?>").unwrap_or(line + 1))
}

/// Length of a quoted string including both quotes.
fn quoted(rest: &str, quote: u8) -> Option<usize> {
    let b = rest.as_bytes();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == quote => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Length of `#[…]`, brackets and strings inside balanced.
fn attribute(rest: &str) -> Option<usize> {
    let b = rest.as_bytes();
    let mut depth = 0usize;
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            q @ (b'\'' | b'"') => {
                i += quoted(&rest[i..], q)?;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Length of a heredoc / nowdoc up to and including its closing label.
fn heredoc(rest: &str) -> Option<usize> {
    let head_len = rest.find('\n')?;
    let label = rest[3..head_len]
        .trim()
        .trim_matches(|c| c == '\'' || c == '"');
    if label.is_empty() || !label.bytes().all(is_ident) {
        // Not a heredoc (`<<<` in broken code): skip the operator.
        return Some(3);
    }
    let mut at = head_len + 1;
    while at <= rest.len() {
        let line_end = rest[at..].find('\n').map_or(rest.len(), |i| at + i);
        let line = rest[at..line_end].trim_start();
        if let Some(after) = line.strip_prefix(label) {
            if !after.bytes().next().is_some_and(is_ident) {
                return Some(line_end - after.len());
            }
        }
        if line_end == rest.len() {
            break;
        }
        at = line_end + 1;
    }
    None
}

const CLASS_WORDS: &[(&str, SymbolKind)] = &[
    ("class", SymbolKind::Class),
    ("interface", SymbolKind::Interface),
    ("trait", SymbolKind::Trait),
    ("enum", SymbolKind::Enum),
];

fn has_word(stmt: &[Tok<'_>], keywords: &[&str]) -> bool {
    stmt.iter()
        .any(|t| matches!(t, Tok::Word(w) if is_any(w, keywords)))
}

fn first_word<'a>(stmt: &[Tok<'a>]) -> Option<&'a str> {
    match stmt.first() {
        Some(Tok::Word(w)) => Some(w),
        _ => None,
    }
}

/// The frame a `{` opens, from the tokens of its statement.
fn brace_frame(stmt: &[Tok<'_>]) -> Frame {
    if matches!(stmt.last(), Some(Tok::Punct("->" | "?->" | "::" | "$"))) {
        return Frame::new(FrameKind::Block);
    }
    let class = stmt.iter().enumerate().find_map(|(i, t)| {
        let Tok::Word(w) = t else { return None };
        // `Foo::class` is a constant.
        if i > 0 && matches!(stmt[i - 1], Tok::Punct("::" | "->" | "?->")) {
            return None;
        }
        CLASS_WORDS
            .iter()
            .find(|(k, _)| lower_eq(w, k))
            .map(|(_, kind)| *kind)
    });
    if let Some(kind) = class {
        return Frame::new(FrameKind::Class(kind));
    }
    let function = stmt
        .iter()
        .position(|t| matches!(t, Tok::Word(w) if is_any(w, &["function", "fn"])));
    if let Some(at) = function {
        let mut frame = Frame::new(FrameKind::Function);
        frame.is_static = has_word(&stmt[..at], &["static"]);
        for t in &stmt[at..] {
            if let Tok::Var(v) = t {
                remember(&mut frame.vars, v);
            }
        }
        return frame;
    }
    if has_word(stmt, &["match"]) {
        return Frame::new(FrameKind::Match);
    }
    let head = first_word(stmt).unwrap_or_default().to_ascii_lowercase();
    let mut frame = Frame::new(if head == "namespace" {
        FrameKind::Namespace
    } else {
        FrameKind::Block
    });
    frame.head = head;
    frame
}

/// Move `name` to the end of `vars` (the most recently used variable comes last).
fn remember(vars: &mut Vec<String>, name: &str) {
    vars.retain(|v| v != name);
    vars.push(name.to_string());
}

fn scan<'a>(toks: &[Tok<'a>]) -> Scan<'a> {
    let mut s = Scan::default();
    for &tok in toks {
        let closed = s.closed.take();
        match tok {
            Tok::Punct("{") => {
                s.stack.push(brace_frame(&s.stmt));
                s.stmt.clear();
            }
            Tok::Punct("}") => {
                while let Some(frame) = s.stack.pop() {
                    if frame.is_brace() {
                        s.closed = Some(frame.head);
                        break;
                    }
                }
                s.stmt.clear();
            }
            Tok::Punct(";") if !matches!(s.stack.last(), Some(f) if f.kind == FrameKind::Paren) => {
                s.stmt.clear();
            }
            Tok::Punct(p @ ("(" | "[")) => {
                s.stack.push(Frame::new(if p == "(" {
                    FrameKind::Paren
                } else {
                    FrameKind::Bracket
                }));
                s.stmt.push(tok);
            }
            Tok::Punct(")" | "]") => {
                if s.stack.last().is_some_and(|f| !f.is_brace()) {
                    s.stack.pop();
                }
                s.stmt.push(tok);
            }
            Tok::Var(name) => {
                // Not `self::$count`, and parameters belong to the function they declare.
                let property = matches!(s.prev, Some(Tok::Punct("::")));
                if !property && name != "$this" && !has_word(&s.stmt, &["function", "fn"]) {
                    let scope = s
                        .stack
                        .iter_mut()
                        .rev()
                        .find(|f| matches!(f.kind, FrameKind::Function | FrameKind::Class(_)));
                    match scope {
                        Some(f) if f.kind == FrameKind::Function => remember(&mut f.vars, name),
                        Some(_) => {}
                        None => remember(&mut s.file_vars, name),
                    }
                }
                s.stmt.push(tok);
            }
            _ => {
                // `} else`, `} catch (…)`: still the same construct.
                if let (Some(head), Tok::Word(_)) = (closed, tok) {
                    if s.stmt.is_empty() {
                        s.closed = Some(head);
                    }
                }
                s.stmt.push(tok);
            }
        }
        if !matches!(tok, Tok::Punct("}") | Tok::Word(_)) {
            s.closed = None;
        }
        s.prev = Some(tok);
    }
    s
}

const CONTROL: &[&str] = &["if", "elseif", "while", "for", "foreach", "switch", "catch"];
const LOOPS: &[&str] = &["for", "foreach", "while", "do", "switch"];
/// Words an expression follows.
const BEFORE_EXPRESSION: &[&str] = &[
    "return", "echo", "print", "throw", "yield", "case", "and", "or", "xor",
];
const VISIBILITY: &[&str] = &["public", "protected", "private"];
const MODIFIERS: &[&str] = &[
    "public",
    "protected",
    "private",
    "static",
    "abstract",
    "final",
    "readonly",
    "var",
];

/// `if (…)` and nothing after it: the statement it controls starts here.
fn after_control_head(stmt: &[Tok<'_>]) -> bool {
    let mut words = stmt.iter().take_while(|t| matches!(t, Tok::Word(_)));
    let control =
        words.all(|t| matches!(t, Tok::Word(w) if is_any(w, CONTROL) || lower_eq(w, "else")));
    let head = stmt
        .iter()
        .position(|t| *t == Tok::Punct("("))
        .unwrap_or(stmt.len());
    if !control || head == 0 || head == stmt.len() {
        return false;
    }
    let mut depth = 0usize;
    for (i, t) in stmt.iter().enumerate().skip(head) {
        match t {
            Tok::Punct("(" | "[") => depth += 1,
            Tok::Punct(")" | "]") => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1 == stmt.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// Statement or expression position in code; `None` where neither starts.
fn code_position(s: &Scan<'_>) -> Option<PhpContext> {
    let top = s.stack.last().map(|f| f.kind);
    let in_group = matches!(top, Some(FrameKind::Paren | FrameKind::Bracket));
    // A parameter list or `catch (…)`: types, which the language server completes.
    if in_group
        && (has_word(&s.stmt, &["function", "fn"])
            || first_word(&s.stmt).is_some_and(|w| lower_eq(w, "catch")))
    {
        return None;
    }
    let in_match = top == Some(FrameKind::Match);
    Some(match s.prev {
        None => PhpContext::Statement,
        Some(Tok::Punct(";")) if in_group => PhpContext::Expression,
        Some(Tok::Punct("{" | ";" | "}")) if in_match => PhpContext::Expression,
        Some(Tok::Punct("{" | ";" | "}")) => PhpContext::Statement,
        Some(Tok::Punct(")")) if !in_group && after_control_head(&s.stmt) => PhpContext::Statement,
        Some(Tok::Punct(":")) => {
            if has_word(&s.stmt, &["function", "fn"]) {
                return None;
            }
            let labelled = first_word(&s.stmt).is_some_and(|w| is_any(w, &["case", "default"]));
            if labelled || after_control_head(&s.stmt[..s.stmt.len() - 1]) {
                PhpContext::Statement
            } else {
                PhpContext::Expression
            }
        }
        Some(Tok::Punct(
            "=" | "=>" | "(" | "[" | "," | "." | "+" | "-" | "*" | "/" | "%" | "!" | "&" | "|"
            | "^" | "~" | "<" | ">" | "?" | "@",
        )) => PhpContext::Expression,
        Some(Tok::Word(w)) if is_any(w, BEFORE_EXPRESSION) => PhpContext::Expression,
        Some(Tok::Word(w)) if is_any(w, &["else", "do"]) => PhpContext::Statement,
        _ => return None,
    })
}

/// `label` and the text to insert, `|` marking where the caret goes.
type Keyword = (&'static str, &'static str);

const DECLARATIONS: &[Keyword] = &[
    ("namespace", "namespace "),
    ("use", "use "),
    ("class", "class "),
    ("interface", "interface "),
    ("trait", "trait "),
    ("enum", "enum "),
    ("abstract", "abstract "),
    ("final", "final "),
    ("readonly", "readonly "),
    ("const", "const "),
    ("declare", "declare(|)"),
];

const STATEMENTS: &[Keyword] = &[
    ("return", "return "),
    ("if", "if (|)"),
    ("foreach", "foreach (|)"),
    ("for", "for (|)"),
    ("while", "while (|)"),
    ("do", "do "),
    ("switch", "switch (|)"),
    ("try", "try "),
    ("throw", "throw "),
    ("echo", "echo "),
    ("print", "print "),
    ("unset", "unset(|)"),
    ("list", "list(|)"),
    ("exit", "exit"),
    ("die", "die"),
];

const EXPRESSIONS: &[Keyword] = &[
    ("new", "new "),
    ("function", "function "),
    ("fn", "fn "),
    ("static", "static"),
    ("match", "match (|)"),
    ("isset", "isset(|)"),
    ("empty", "empty(|)"),
    ("array", "array(|)"),
    ("clone", "clone "),
    ("true", "true"),
    ("false", "false"),
    ("null", "null"),
    ("include", "include "),
    ("include_once", "include_once "),
    ("require", "require "),
    ("require_once", "require_once "),
];

fn item(label: &str, insert: &str, kind: PhpCompletionKind) -> PhpCompletionItem {
    let caret = insert.find('|');
    PhpCompletionItem {
        label: label.to_string(),
        insert: insert.replacen('|', "", 1),
        kind,
        detail: None,
        caret: caret.map(|at| insert[..at].encode_utf16().count()),
    }
}

fn keyword((label, insert): Keyword) -> PhpCompletionItem {
    item(label, insert, PhpCompletionKind::Keyword)
}

fn code_items(s: &Scan<'_>, context: PhpContext) -> Vec<PhpCompletionItem> {
    let function = s
        .stack
        .iter()
        .rposition(|f| matches!(f.kind, FrameKind::Function | FrameKind::Class(_)))
        .filter(|i| s.stack[*i].kind == FrameKind::Function);
    let class = s
        .stack
        .iter()
        .rposition(|f| matches!(f.kind, FrameKind::Class(_)));
    // `$this`: the method the code is in (closures inherit it) is not static.
    let has_this = class.is_some_and(|c| {
        s.stack[c + 1..]
            .iter()
            .find(|f| f.kind == FrameKind::Function)
            .is_some_and(|method| !method.is_static)
    });
    let vars = function.map_or(&s.file_vars, |i| &s.stack[i].vars);
    let mut items: Vec<PhpCompletionItem> = vars
        .iter()
        .rev()
        .map(|v| item(v, v, PhpCompletionKind::Variable))
        .collect();
    if has_this {
        items.push(item("$this", "$this", PhpCompletionKind::Variable));
    }

    let mut keywords: Vec<Keyword> = Vec::new();
    if context != PhpContext::Expression {
        // `} else`, `} catch`: continuations of the block that just ended.
        match s.closed.as_deref().filter(|_| s.stmt.is_empty()) {
            Some("if" | "elseif") => keywords.extend([("else", "else "), ("elseif", "elseif (|)")]),
            Some("try" | "catch") => {
                keywords.extend([("catch", "catch (|)"), ("finally", "finally ")]);
            }
            Some("do") => keywords.push(("while", "while (|);")),
            _ => {}
        }
        keywords.extend(STATEMENTS);
        let scope_start = function.map_or(0, |i| i + 1);
        if s.stack[scope_start..]
            .iter()
            .any(|f| LOOPS.contains(&f.head.as_str()))
        {
            keywords.extend([("break", "break;"), ("continue", "continue;")]);
        }
        if function.is_some() {
            keywords.push(("global", "global "));
        }
    }
    keywords.extend(EXPRESSIONS);
    if function.is_some() {
        keywords.push(("yield", "yield "));
    }
    if context == PhpContext::Expression {
        keywords.extend([("throw", "throw "), ("print", "print ")]);
    }
    if class.is_some() {
        keywords.extend([("self", "self::"), ("parent", "parent::")]);
    }
    if context == PhpContext::File {
        keywords.extend(DECLARATIONS);
    }
    items.extend(keywords.into_iter().map(keyword));
    items
}

/// Modifiers and member keywords that may follow the modifiers typed so far.
fn member_keywords(kind: SymbolKind, typed: &[&str]) -> Vec<Keyword> {
    let has = |k: &str| typed.iter().any(|t| lower_eq(t, k));
    let interface = kind == SymbolKind::Interface;
    let plain = !interface && kind != SymbolKind::Enum;
    let mut out: Vec<Keyword> = Vec::new();
    if !typed
        .iter()
        .any(|t| is_any(t, VISIBILITY) || lower_eq(t, "var"))
    {
        out.push(("public", "public "));
        if !interface {
            out.extend([("protected", "protected "), ("private", "private ")]);
        }
    }
    out.push(("function", "function "));
    if !has("static") && !has("readonly") {
        out.push(("static", "static "));
    }
    if !has("static") && !has("abstract") && !has("readonly") {
        out.push(("const", "const "));
    }
    // Neither goes with `private`, nor with each other.
    let closed = has("abstract") || has("final") || has("readonly") || has("private");
    if plain && !closed {
        out.push(("abstract", "abstract "));
    }
    if !interface && !closed {
        out.push(("final", "final "));
    }
    if plain && !has("readonly") && !has("static") && !has("abstract") {
        out.push(("readonly", "readonly "));
    }
    if typed.is_empty() {
        if !interface {
            out.push(("use", "use "));
        }
        if plain {
            out.push(("var", "var "));
        }
        if kind == SymbolKind::Enum {
            out.push(("case", "case "));
        }
    }
    out
}

/// Whitespace the line of `offset` starts with.
fn line_indent(src: &str, offset: usize) -> &str {
    let line = &src[src[..offset].rfind('\n').map_or(0, |i| i + 1)..offset];
    &line[..line.len() - line.trim_start().len()]
}

/// The methods of parents and interfaces as stubs; `typed` are the words of the declaration
/// so far (modifiers, possibly `function`).
fn override_items(
    index: &mut ProjectIndex,
    file: &FileIndex,
    src: &str,
    offset: usize,
    typed: &[&str],
) -> Vec<PhpCompletionItem> {
    let has = |k: &str| typed.iter().any(|t| lower_eq(t, k));
    if has("abstract") || has("readonly") || has("var") {
        return Vec::new();
    }
    let targets = generate::targets(file, src, offset, index);
    if targets.class_kind == Some(SymbolKind::Interface) {
        return Vec::new();
    }
    let indent = line_indent(src, offset);
    let unit = if indent.contains('\t') { "\t" } else { "    " };
    let stub = |t: &MethodTarget| {
        let mut head = String::new();
        if !has("function") {
            if !typed.iter().any(|w| is_any(w, VISIBILITY)) {
                let visibility = match t.visibility {
                    Visibility::Protected => "protected",
                    _ => "public",
                };
                head.push_str(visibility);
                head.push(' ');
            }
            if t.is_static && !has("static") {
                head.push_str("static ");
            }
            head.push_str("function ");
        }
        let mut it = item(
            &t.name,
            &format!(
                "{head}{}\n{indent}{{\n{indent}{unit}|\n{indent}}}",
                // The marker of the caret must be the only `|`: union types keep theirs.
                t.signature.replace('|', "\u{1}")
            ),
            PhpCompletionKind::Method,
        );
        it.insert = it.insert.replace('\u{1}', "|");
        it.detail = Some(short_name(&t.owner).to_string());
        it
    };
    targets
        .implement_methods
        .iter()
        .chain(&targets.override_methods)
        // With `function` typed the modifiers are fixed: only methods that fit them.
        .filter(|t| t.is_static == has("static") || (t.is_static && !has("function")))
        .map(stub)
        .collect()
}

/// Completion from the context at `offset` (bytes) of `src`.
pub fn complete(
    index: &mut ProjectIndex,
    file: &FileIndex,
    src: &str,
    offset: usize,
) -> Option<PhpCompletion> {
    let b = src.as_bytes();
    let mut from = offset;
    while from > 0 && is_ident(b[from - 1]) {
        from -= 1;
    }
    if b.get(from).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let toks = tokens(src, from)?;
    let s = scan(&toks);
    // Member access, a variable or a qualified name being typed: the language server's.
    match s.prev {
        Some(Tok::Punct("->" | "?->" | "::" | "$")) => return None,
        Some(Tok::Word(w)) if w.ends_with('\\') && src[..from].ends_with('\\') => return None,
        _ => {}
    }
    let class = s
        .stack
        .iter()
        .rev()
        .find_map(|f| match f.kind {
            FrameKind::Class(kind) => Some(Some(kind)),
            FrameKind::Function => Some(None),
            _ => None,
        })
        .flatten();

    let (context, items) = if let Some(kind) = class {
        if !s.stack.last().is_some_and(Frame::is_brace) {
            return None;
        }
        let mut typed = Vec::new();
        for t in &s.stmt {
            match t {
                Tok::Word(w) => typed.push(*w),
                _ => return None,
            }
        }
        let (modifiers, function) = match typed.split_last() {
            Some((last, rest)) if lower_eq(last, "function") => (rest, true),
            _ => (&typed[..], false),
        };
        if !modifiers.iter().all(|w| is_any(w, MODIFIERS)) {
            return None;
        }
        let mut items: Vec<PhpCompletionItem> = if function {
            Vec::new()
        } else {
            member_keywords(kind, modifiers)
                .into_iter()
                .map(keyword)
                .collect()
        };
        items.extend(override_items(index, file, src, from, &typed));
        if function && items.is_empty() {
            return None;
        }
        let context = if typed.is_empty() {
            PhpContext::ClassBody
        } else {
            PhpContext::ClassMember
        };
        (context, items)
    } else {
        let mut context = code_position(&s)?;
        let nested = s
            .stack
            .iter()
            .any(|f| !matches!(f.kind, FrameKind::Namespace));
        if context == PhpContext::Statement && !nested {
            context = PhpContext::File;
        }
        (context, code_items(&s, context))
    };
    Some(PhpCompletion {
        from,
        to: offset,
        items,
        context: Some(context),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    fn complete_at(marked: &str) -> Option<PhpCompletion> {
        let offset = marked.find('|').expect("caret");
        let src = marked.replacen('|', "", 1);
        let dir = tempfile::tempdir().unwrap();
        let mut index = ProjectIndex::new(dir.path(), Default::default());
        let file = parser::index_source("src/Draft.php", &src);
        complete(&mut index, &file, &src, offset)
    }

    fn labels(marked: &str) -> Vec<String> {
        complete_at(marked)
            .map(|c| c.items.into_iter().map(|i| i.label).collect())
            .unwrap_or_default()
    }

    fn context(marked: &str) -> Option<PhpContext> {
        complete_at(marked).and_then(|c| c.context)
    }

    const METHOD: &str = "<?php
namespace App;

class Greeter extends Base
{
    private int $count = 0;

    public function greet(User $user, string $name): string
    {
        $greeting = 'Hello {$name}'; // not $comment
        foreach ($user->roles() as $role) {
            self::$total++;
            @@
        }
    }
}
";

    fn in_method(code: &str) -> String {
        METHOD.replace("@@", code)
    }

    #[test]
    fn a_method_body_offers_locals_this_and_statement_keywords() {
        let all = labels(&in_method("|"));
        assert_eq!(
            &all[..5],
            // The most recently used variable first.
            ["$role", "$user", "$greeting", "$name", "$this"],
            "{all:?}"
        );
        for k in [
            "return", "if", "foreach", "new", "throw", "break", "continue", "self", "yield",
        ] {
            assert!(all.iter().any(|l| l == k), "{k} in {all:?}");
        }
        for k in [
            "public",
            "namespace",
            "class",
            "$count",
            "$total",
            "$comment",
            "else",
        ] {
            assert!(!all.iter().any(|l| l == k), "{k} in {all:?}");
        }
        assert_eq!(context(&in_method("|")), Some(PhpContext::Statement));
    }

    #[test]
    fn a_word_being_typed_is_replaced() {
        let src = in_method("ret|");
        let c = complete_at(&src).unwrap();
        let at = src.find('|').unwrap();
        assert_eq!((c.from, c.to), (at - 3, at));
        let ret = c.items.iter().find(|i| i.label == "return").unwrap();
        assert_eq!((ret.insert.as_str(), ret.caret), ("return ", None));
        let if_ = c.items.iter().find(|i| i.label == "if").unwrap();
        assert_eq!((if_.insert.as_str(), if_.caret), ("if ()", Some(4)));
    }

    #[test]
    fn expressions_offer_variables_and_expression_keywords() {
        for code in [
            "$x = |",
            "return |",
            "foo($x, |",
            "$x = [1, |",
            "echo $a . |",
            "$a ? $b : |",
        ] {
            let all = labels(&in_method(code));
            assert_eq!(
                context(&in_method(code)),
                Some(PhpContext::Expression),
                "{code}"
            );
            for k in ["$user", "$this", "new", "fn", "match", "null"] {
                assert!(all.iter().any(|l| l == k), "{k} for {code}: {all:?}");
            }
            for k in ["return", "if", "foreach", "break"] {
                assert!(!all.iter().any(|l| l == k), "{k} for {code}: {all:?}");
            }
        }
    }

    #[test]
    fn nothing_where_the_language_server_completes() {
        for code in [
            "$user->|",
            "$user?->na|",
            "User::|",
            "$gr|",
            "$|",
            "new |",
            "new Us|",
            "\\App\\Mo|",
            "$user instanceof |",
            "$user |",
            "$x = 'in a string |",
            "// in a comment |",
            "/* block | */",
            "$f = function (|",
            "$f = fn (int |",
            "try {} catch (|",
            "foreach ($a as |",
            "$x = 12|",
            "$x = <<<EOT\n text |\nEOT;",
        ] {
            assert_eq!(
                complete_at(&in_method(code)).map(|c| c.items.len()),
                None,
                "{code}"
            );
        }
    }

    #[test]
    fn statements_start_after_control_heads_and_labels() {
        for code in [
            "if ($a) |",
            "if ($a) { } else |",
            "while (foo($a)) |",
            "switch ($a) { case 1: |",
            "if ($a): |",
            "$x = <<<EOT\n text\n EOT;\n|",
            "$s = \"a \\\" {$b}\"; |",
            "#[Pure] |",
        ] {
            assert_eq!(
                context(&in_method(code)),
                Some(PhpContext::Statement),
                "{code}"
            );
        }
        assert_eq!(context(&in_method("if ($a) foo() |")), None);
        // `match` arms are expressions.
        assert_eq!(
            context(&in_method("$x = match ($a) { |")),
            Some(PhpContext::Expression)
        );
    }

    #[test]
    fn block_continuations_come_first() {
        // Right after the variables.
        let keywords = |code: &str| -> Vec<String> {
            labels(&in_method(code))
                .into_iter()
                .filter(|l| !l.starts_with('$'))
                .take(2)
                .collect()
        };
        assert_eq!(keywords("if ($a) { } |"), ["else", "elseif"]);
        assert_eq!(keywords("if ($a) { } el|"), ["else", "elseif"]);
        assert_eq!(keywords("try { } catch (E $e) { } |"), ["catch", "finally"]);
        assert_eq!(keywords("if ($a) { } $b = 1; |"), ["return", "if"]);
    }

    #[test]
    fn closures_and_static_methods() {
        // A closure has its own variables (parameters and `use`), and still `$this`.
        let all = labels(&in_method("$f = function ($item) use ($greeting) { |"));
        assert_eq!(&all[..3], ["$greeting", "$item", "$this"], "{all:?}");
        assert!(!all.contains(&"break".to_string()));
        let src = "<?php\nclass A {\n    public static function make(int $n): static\n    {\n        |\n    }\n}\n";
        let all = labels(src);
        assert_eq!(all[0], "$n");
        assert!(!all.contains(&"$this".to_string()));
        assert!(all.contains(&"self".to_string()));
        // A function outside a class.
        let all = labels("<?php\n$top = 1;\nfunction run(array $items) {\n    |\n}\n");
        assert_eq!(all[0], "$items");
        assert!(!all
            .iter()
            .any(|l| l == "$top" || l == "$this" || l == "self"));
    }

    #[test]
    fn a_class_body_offers_modifiers_and_member_keywords() {
        let class = |code: &str| {
            format!("<?php\nclass A\n{{\n    use HasFactory;\n\n    {code}\n\n    public function a() {{}}\n}}\n")
        };
        assert_eq!(
            labels(&class("|")),
            [
                "public",
                "protected",
                "private",
                "function",
                "static",
                "const",
                "abstract",
                "final",
                "readonly",
                "use",
                "var"
            ]
        );
        assert_eq!(context(&class("pub|")), Some(PhpContext::ClassBody));
        assert_eq!(context(&class("public st|")), Some(PhpContext::ClassMember));
        assert_eq!(
            labels(&class("public |")),
            ["function", "static", "const", "abstract", "final", "readonly"]
        );
        assert_eq!(labels(&class("private static |")), ["function"]);
        assert_eq!(
            labels(&class("#[Deprecated('x')]\n    abstract |")),
            ["public", "protected", "private", "function", "static"]
        );
        // Not in declarations themselves.
        for code in [
            "public function |",
            "public function a(|",
            "private int |",
            "private $a = |",
            "const A = |",
            "use |",
        ] {
            assert_eq!(
                complete_at(&class(code)).map(|c| c.items.len()),
                None,
                "{code}"
            );
        }
    }

    #[test]
    fn interfaces_and_enums_have_their_own_members() {
        assert_eq!(
            labels("<?php\ninterface A\n{\n    |\n}\n"),
            ["public", "function", "static", "const"]
        );
        let all = labels("<?php\nenum Suit: string\n{\n    |\n}\n");
        assert!(all.contains(&"case".to_string()) && all.contains(&"final".to_string()));
        assert!(!all
            .iter()
            .any(|l| l == "abstract" || l == "readonly" || l == "var"));
    }

    #[test]
    fn the_file_level_offers_declarations_and_statements() {
        for src in [
            "<?php\n|",
            "<?php\nnamespace App;\n\nuse App\\Models\\User;\n\n|\nclass A {}\n",
            "<?php\nnamespace App {\n    |\n}\n",
            "<p>text</p>\n<?php |",
        ] {
            let all = labels(src);
            assert_eq!(context(src), Some(PhpContext::File), "{src}");
            for k in [
                "namespace",
                "use",
                "class",
                "interface",
                "trait",
                "enum",
                "function",
                "if",
                "return",
            ] {
                assert!(all.iter().any(|l| l == k), "{k} in {all:?}");
            }
            assert!(
                !all.iter().any(|l| l == "public" || l == "$this"),
                "{all:?}"
            );
        }
        // File-level variables.
        assert_eq!(labels("<?php\n$a = 1;\n$b = $a;\n|")[..2], ["$a", "$b"]);
        // Outside PHP there is nothing to complete.
        assert_eq!(
            complete_at("<p>|</p>\n<?php echo 1;").map(|c| c.items.len()),
            None
        );
        assert_eq!(
            complete_at("<?php echo 1; ?>\n<p>|</p>").map(|c| c.items.len()),
            None
        );
        // A block at file level is a statement position, not a declaration one.
        assert_eq!(
            context("<?php\nif ($a) {\n    |\n}\n"),
            Some(PhpContext::Statement)
        );
    }

    #[test]
    fn inherited_methods_are_offered_as_stubs() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = ProjectIndex::new(dir.path(), Default::default());
        index.update_file(
            "src/Base.php",
            "<?php\nnamespace App;\nabstract class Base implements \\Countable {\n    protected function hook(int|string $id, ?User $user = null): void {}\n    abstract public function name(): string;\n    public static function make(): static {}\n    private function hidden(): void {}\n    final public function locked(): void {}\n}\n",
        );
        let run = |index: &mut ProjectIndex, code: &str| {
            let marked = format!("<?php\nnamespace App;\nclass Child extends Base\n{{\n    public function existing(): void {{}}\n\n    {code}\n}}\n");
            let offset = marked.find('|').unwrap();
            let src = marked.replacen('|', "", 1);
            index.update_file("src/Child.php", &src);
            let file = parser::index_source("src/Child.php", &src);
            complete(index, &file, &src, offset).map(|c| c.items)
        };
        let methods = |items: Vec<PhpCompletionItem>| -> Vec<PhpCompletionItem> {
            items
                .into_iter()
                .filter(|i| i.kind == PhpCompletionKind::Method)
                .collect()
        };

        let items = methods(run(&mut index, "|").unwrap());
        let names: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        // To implement first; nothing private, final or already defined.
        assert_eq!(names, ["name", "hook", "make"]);
        let hook = &items[1];
        assert_eq!(
            hook.insert,
            "protected function hook(int|string $id, ?User $user = null): void\n    {\n        \n    }"
        );
        assert_eq!(hook.caret, Some(hook.insert.len() - "\n    }".len()));
        assert_eq!(hook.detail.as_deref(), Some("Base"));
        assert!(items[2]
            .insert
            .starts_with("public static function make(): static\n"));

        // Typed modifiers are kept as they are.
        let items = methods(run(&mut index, "public |").unwrap());
        assert!(
            items[1].insert.starts_with("function hook("),
            "{}",
            items[1].insert
        );
        // After `function` only the name and signature, for methods that fit `static`.
        let items = run(&mut index, "public function ho|").unwrap();
        assert_eq!(
            items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            ["name", "hook"]
        );
        assert!(items[1].insert.starts_with("hook(int|string $id"));
        let items = run(&mut index, "public static function |").unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].insert.starts_with("make(): static\n"));
    }
}
