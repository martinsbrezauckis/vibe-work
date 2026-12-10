//! The one test-module rule for source scans that read Rust files as runtime text (listener binds, proxy routes).
//!
//! A scan that stopped only at a plain `#[cfg(test)] mod x {` read the text of a module gated by anything more, such
//! as `#[cfg(all(test, unix))]`, as product code (the 0.1.25 night: `own_bind_sites` and the browser wording guard
//! went red on test text); the first shared rule then looked for `#[cfg(` and a closing brace by text and could be
//! made to blank a shipped module (a `cfg(test)` inside a comment or raw string, or a comment after a closing brace).
//! The rule, shared by every scan and replayed from `tests/public/fixtures/rust_runtime_text_cases.json` in each
//! language that has a scan:
//! - the text is read as Rust tokens: comments (line, doc and nested block), strings (normal, byte, C and raw with any
//!   number of `#`) and character literals are single tokens, so a cfg, a brace or a `mod` inside one is never read;
//! - a module is a gate when a real `#[cfg(...)]` attribute whose predicate holds only under `cargo test` (`test`, or
//!   `all(...)` with such an argument), possibly followed by more attributes and a visibility, is followed by an inline
//!   `mod name {`;
//! - the gate counts only at item level: the attribute is not inside a macro invocation (`name!( )`, `[ ]` or `{ }`), a
//!   `macro_rules!` body, a function or any other block, because a macro can consume `#[cfg(test)]` and emit the module
//!   without it. Item level is the file itself or the body of an inline module; a module whose own attributes include
//!   anything but the plain ones (`doc`, `allow`, `warn`, `deny`, `forbid`, `expect`, `cfg`, `path`, `macro_use`,
//!   `deprecated`, `must_use`, `rustfmt::`, `clippy::`) is not trusted either: a `cfg_attr` or an attribute macro on it,
//!   or on a module around it, may rewrite what is inside;
//! - a gate is blanked from its attribute to its matching closing brace, found by brace depth over tokens; line breaks
//!   stay, so line numbers stay true, and the code after it is still read;
//! - fail closed: text that cannot be tokenised (an unterminated string or comment) or whose brackets do not pair, a
//!   module whose closing brace is not found, a bodiless `mod name;`, a `cfg_attr`, an inner `#![cfg(test)]` and any
//!   other cfg are all kept, so a scan reads more, never less.
//!
//! Included with `#[path]` by the scans, which keeps it std-only.
#![allow(dead_code)]

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ident,
    Number,
    Literal,
    Lifetime,
    Punct,
}

#[derive(Clone, Copy)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
}

/// The runtime part of `source`: every line kept as it is, except that test-gated module bodies become spaces.
pub fn runtime_text(source: &str) -> String {
    let Some(tokens) = tokenize(source) else {
        return source.to_owned();
    };
    let Some((levels, modules)) = item_scope(source, &tokens) else {
        return source.to_owned();
    };
    let mut regions = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let found = if levels[at] {
            gate(source, &tokens, at)
        } else {
            None
        };
        let Some((predicate, opening)) = found else {
            at += 1;
            continue;
        };
        match balanced(source, &tokens, opening, '{', '}') {
            Some(closing) if modules[opening] && test_only(predicate) => {
                regions.push((tokens[at].start, tokens[closing].end));
                at = closing + 1;
            }
            _ => at = opening + 1,
        }
    }
    let mut text = source.to_owned();
    for (start, end) in regions.into_iter().rev() {
        let blanked: String = text[start..end]
            .chars()
            .map(|c| {
                if c == '\n' {
                    "\n".to_owned()
                } else {
                    " ".repeat(c.len_utf8())
                }
            })
            .collect();
        text.replace_range(start..end, &blanked);
    }
    text
}

/// The 1-based number and text of every non-blank line of the runtime text.
pub fn runtime_lines(source: &str) -> Vec<(usize, String)> {
    runtime_text(source)
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| (index + 1, line.to_owned()))
        .collect()
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Rust tokens of `text` without whitespace and comments; `None` when a string or comment is unterminated.
fn tokenize(text: &str) -> Option<Vec<Token>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        if c.is_whitespace() {
            i += 1;
        } else if at_pair(&chars, i, '/', '/') {
            while i < chars.len() && chars[i].1 != '\n' {
                i += 1;
            }
        } else if at_pair(&chars, i, '/', '*') {
            i = block_comment_end(&chars, i)?;
        } else {
            let inside_word = i > 0 && is_ident(chars[i - 1].1);
            let (kind, end) = token_at(&chars, i, inside_word)?;
            let end_byte = chars.get(end).map_or(text.len(), |&(byte, _)| byte);
            tokens.push(Token {
                kind,
                start: chars[i].0,
                end: end_byte,
            });
            i = end;
        }
    }
    Some(tokens)
}

fn at_pair(chars: &[(usize, char)], i: usize, first: char, second: char) -> bool {
    chars.get(i).is_some_and(|&(_, c)| c == first)
        && chars.get(i + 1).is_some_and(|&(_, c)| c == second)
}

fn char_at(chars: &[(usize, char)], i: usize) -> Option<char> {
    chars.get(i).map(|&(_, c)| c)
}

/// The index just past a (nested) block comment that opens at `i`.
fn block_comment_end(chars: &[(usize, char)], i: usize) -> Option<usize> {
    let (mut depth, mut j) = (1_usize, i + 2);
    while j < chars.len() && depth > 0 {
        if at_pair(chars, j, '/', '*') {
            depth += 1;
            j += 2;
        } else if at_pair(chars, j, '*', '/') {
            depth -= 1;
            j += 2;
        } else {
            j += 1;
        }
    }
    (depth == 0).then_some(j)
}

/// The index just past a string or character literal whose opening quote is at `i`; escapes are skipped.
fn quoted_end(chars: &[(usize, char)], i: usize, quote: char) -> Option<usize> {
    let mut j = i + 1;
    while j < chars.len() {
        match chars[j].1 {
            '\\' => j += 2,
            c if c == quote => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// What starts at an `r`, `br` or `cr`: no raw string, a raw string that never closes, or one ending just before an index.
enum Raw {
    No,
    Unterminated,
    Ends(usize),
}

/// A raw string (`r"…"`, `br#"…"#`, `cr##"…"##`) that starts at `i`.
fn raw_string(chars: &[(usize, char)], i: usize) -> Raw {
    let mut j = i;
    if matches!(char_at(chars, j), Some('b' | 'c')) {
        j += 1;
    }
    if char_at(chars, j) != Some('r') {
        return Raw::No;
    }
    j += 1;
    let mut hashes = 0;
    while char_at(chars, j) == Some('#') {
        hashes += 1;
        j += 1;
    }
    if char_at(chars, j) != Some('"') {
        return Raw::No;
    }
    for k in j + 1..chars.len() {
        if chars[k].1 == '"' && (1..=hashes).all(|n| char_at(chars, k + n) == Some('#')) {
            return Raw::Ends(k + 1 + hashes);
        }
    }
    Raw::Unterminated
}

/// A `'` starts a character literal (`'x'`, `'\n'`, `'}'`) or a lifetime (`'a`): its kind and the index past it.
fn quote_token(chars: &[(usize, char)], i: usize) -> Option<(Kind, usize)> {
    if char_at(chars, i + 1) == Some('\\') {
        // The escaped character is skipped before the closing quote is looked for (`'\''`, `'\n'`, `'\u{7f}'`).
        return quoted_end(chars, i + 2, '\'').map(|end| (Kind::Literal, end));
    }
    if char_at(chars, i + 2) == Some('\'') {
        return Some((Kind::Literal, i + 3));
    }
    let mut j = i + 1;
    while char_at(chars, j).is_some_and(is_ident) {
        j += 1;
    }
    Some((Kind::Lifetime, j))
}

fn token_at(chars: &[(usize, char)], i: usize, inside_word: bool) -> Option<(Kind, usize)> {
    let c = chars[i].1;
    if matches!(c, 'r' | 'b' | 'c') && !inside_word {
        match raw_string(chars, i) {
            Raw::Ends(end) => return Some((Kind::Literal, end)),
            Raw::Unterminated => return None,
            Raw::No => {}
        }
        if matches!(c, 'b' | 'c') && char_at(chars, i + 1) == Some('"') {
            return quoted_end(chars, i + 1, '"').map(|end| (Kind::Literal, end));
        }
        if c == 'b' && char_at(chars, i + 1) == Some('\'') {
            return quoted_end(chars, i + 1, '\'').map(|end| (Kind::Literal, end));
        }
    }
    match c {
        '"' => quoted_end(chars, i, '"').map(|end| (Kind::Literal, end)),
        '\'' => quote_token(chars, i),
        c if c.is_alphabetic() || c == '_' => Some((Kind::Ident, run_of_ident(chars, i))),
        c if c.is_ascii_digit() => Some((Kind::Number, run_of_ident(chars, i))),
        _ => Some((Kind::Punct, i + 1)),
    }
}

fn run_of_ident(chars: &[(usize, char)], i: usize) -> usize {
    let mut j = i + 1;
    while char_at(chars, j).is_some_and(is_ident) {
        j += 1;
    }
    j
}

fn is_punct(text: &str, tokens: &[Token], at: usize, value: char) -> bool {
    tokens
        .get(at)
        .is_some_and(|t| t.kind == Kind::Punct && text[t.start..t.end].starts_with(value))
}

fn is_ident_token(text: &str, tokens: &[Token], at: usize, value: Option<&str>) -> bool {
    tokens
        .get(at)
        .is_some_and(|t| t.kind == Kind::Ident && value.is_none_or(|v| &text[t.start..t.end] == v))
}

/// The index of the token that closes the `opening` token at `at` (by depth); `None` when it never closes.
fn balanced(
    text: &str,
    tokens: &[Token],
    at: usize,
    opening: char,
    closing: char,
) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate().skip(at) {
        if token.kind != Kind::Punct {
            continue;
        }
        let c = text[token.start..token.end].chars().next();
        if c == Some(opening) {
            depth += 1;
        } else if c == Some(closing) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// Attributes that cannot change what an item is compiled to (they only describe, silence or locate it, or drop it).
const PLAIN_ATTRIBUTES: &[&str] = &[
    "doc",
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "cfg",
    "path",
    "macro_use",
    "deprecated",
    "must_use",
    "rustfmt",
    "clippy",
];

fn first_char(text: &str, token: Token) -> Option<char> {
    text[token.start..token.end].chars().next()
}

/// The index of the `opening` token that the `closing` token at `at` closes, counted backwards by depth.
fn opener_before(
    text: &str,
    tokens: &[Token],
    at: usize,
    opening: char,
    closing: char,
) -> Option<usize> {
    let mut depth = 0_usize;
    for index in (0..=at).rev() {
        let token = tokens[index];
        if token.kind != Kind::Punct {
            continue;
        }
        let c = first_char(text, token);
        if c == Some(closing) {
            depth += 1;
        } else if c == Some(opening) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// Whether every outer attribute right before the item whose first token is `at` is a plain one (an inner `#![..]`
/// ends them).
fn plain_attributes_before(text: &str, tokens: &[Token], mut at: usize) -> bool {
    while at > 0 && is_punct(text, tokens, at - 1, ']') {
        let Some(opening) = opener_before(text, tokens, at - 1, '[', ']') else {
            return false;
        };
        if opening >= 1 && is_punct(text, tokens, opening - 1, '#') {
            let plain = tokens.get(opening + 1).is_some_and(|name| {
                name.kind == Kind::Ident && PLAIN_ATTRIBUTES.contains(&&text[name.start..name.end])
            });
            if !plain {
                return false;
            }
            at = opening - 1;
        } else {
            break;
        }
    }
    true
}

/// Whether the `{` at token `at` opens an inline module `mod name {` whose attributes are all plain.
fn is_module_opening(text: &str, tokens: &[Token], at: usize) -> bool {
    if at < 2
        || !is_ident_token(text, tokens, at - 2, Some("mod"))
        || !is_ident_token(text, tokens, at - 1, None)
    {
        return false;
    }
    let mut start = at - 2;
    if start >= 1 && is_ident_token(text, tokens, start - 1, Some("pub")) {
        start -= 1;
    } else if start >= 1 && is_punct(text, tokens, start - 1, ')') {
        // `pub(crate) mod`: only a `pub(...)` visibility may sit in front of the keyword.
        let Some(opening) = opener_before(text, tokens, start - 1, '(', ')') else {
            return false;
        };
        if opening < 1 || !is_ident_token(text, tokens, opening - 1, Some("pub")) {
            return false;
        }
        start = opening - 1;
    }
    if start >= 1 {
        let before = tokens[start - 1];
        if before.kind != Kind::Punct
            || !matches!(first_char(text, before), Some(';' | '{' | '}' | ']'))
        {
            return false;
        }
    }
    plain_attributes_before(text, tokens, start)
}

/// For every token whether it stands at item level (the file, or the body of a trusted inline module), and which `{`
/// tokens open such a module. `None` when the brackets do not pair, which keeps all text.
fn item_scope(text: &str, tokens: &[Token]) -> Option<(Vec<bool>, Vec<bool>)> {
    let mut stack: Vec<(char, bool)> = Vec::new(); // the closer expected, and whether it ends a trusted module body
    let mut outside = 0_usize; // open brackets that are not trusted module bodies
    let mut levels = Vec::with_capacity(tokens.len());
    let mut modules = vec![false; tokens.len()];
    for (at, token) in tokens.iter().enumerate() {
        levels.push(outside == 0);
        if token.kind != Kind::Punct {
            continue;
        }
        match first_char(text, *token) {
            Some(c @ ('(' | '[' | '{')) => {
                let module = c == '{' && outside == 0 && is_module_opening(text, tokens, at);
                if module {
                    modules[at] = true;
                } else {
                    outside += 1;
                }
                let closer = match c {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                };
                stack.push((closer, module));
            }
            Some(c @ (')' | ']' | '}')) => match stack.pop() {
                Some((expected, module)) if expected == c => {
                    if !module {
                        outside -= 1;
                    }
                }
                _ => return None,
            },
            _ => {}
        }
    }
    stack.is_empty().then_some((levels, modules))
}

/// The predicate and the index of the opening brace when the tokens at `at` are `#[cfg(P)]`, more attributes, a
/// visibility and `mod name {`.
fn gate<'a>(text: &'a str, tokens: &[Token], at: usize) -> Option<(&'a str, usize)> {
    if !(is_punct(text, tokens, at, '#')
        && is_punct(text, tokens, at + 1, '[')
        && is_ident_token(text, tokens, at + 2, Some("cfg"))
        && is_punct(text, tokens, at + 3, '('))
    {
        return None;
    }
    let close = balanced(text, tokens, at + 3, '(', ')')?;
    if !is_punct(text, tokens, close + 1, ']') {
        return None;
    }
    let predicate = &text[tokens[at + 3].end..tokens[close].start];
    let mut next = close + 2;
    while is_punct(text, tokens, next, '#') && is_punct(text, tokens, next + 1, '[') {
        next = balanced(text, tokens, next + 1, '[', ']')? + 1;
    }
    if is_ident_token(text, tokens, next, Some("pub")) {
        next += 1;
        if is_punct(text, tokens, next, '(') {
            next = balanced(text, tokens, next, '(', ')')? + 1;
        }
    }
    (is_ident_token(text, tokens, next, Some("mod"))
        && is_ident_token(text, tokens, next + 1, None)
        && is_punct(text, tokens, next + 2, '{'))
    .then_some((predicate, next + 2))
}

/// Whether a `cfg` predicate holds only under `cargo test`: `test`, or `all(...)` with such an argument.
fn test_only(predicate: &str) -> bool {
    let text = predicate.trim();
    if text == "test" {
        return true;
    }
    text.strip_prefix("all(")
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|inner| cfg_arguments(inner).into_iter().any(test_only))
}

/// The arguments of `all(...)` split at top-level commas; parentheses and quoted strings nest.
fn cfg_arguments(text: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let (mut depth, mut quoted, mut start) = (0_i32, false, 0);
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        if quoted {
            if c == '\\' {
                chars.next();
            } else if c == '"' {
                quoted = false;
            }
        } else if c == '"' {
            quoted = true;
        } else if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
        } else if c == ',' && depth == 0 {
            arguments.push(text[start..at].trim());
            start = at + 1;
        }
    }
    arguments.push(text[start..].trim());
    arguments.retain(|argument| !argument.is_empty());
    arguments
}
