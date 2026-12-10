//! Which `word()` forms can be a shell function definition, for the command identity check.
//! Depends on the [`Shell`] readings of `gitparse_shell`.

use super::shell::Shell;

/// True for a Bash function definition's first word (`f()`, `f(){`, and every other name Bash accepts, such as `f]()`,
/// `f[1]()`, `f}()` or `[A]::B()`). `defs` says (for a reading whose interpreter is known to be Bash; otherwise it is always true) whether the command text has any `()` that Bash could take as a
/// definition ([`definition_possible`]). Exempt are only words that cannot define a function. On the POSIX readings
/// that is a word starting with an unquoted `$` (Bash answers `not a valid identifier`) or, where `defs` is false, any `()` that no compound
/// command follows (Bash answers with a syntax error: `[guid]::NewGuid().ToString()`, `x();`, `x() | cat`). On the
/// Windows reading it is a PowerShell method call (`$x.Y()`, `[Type]::M()`), which no PowerShell definition can look
/// like. Holding one asked the person for a Git identity in a dialog with no deadline.
pub(super) fn defines_function(word: &str, shell: Shell, defs: bool) -> bool {
    if !word.contains("()") {
        return false;
    }
    match shell {
        Shell::Posix | Shell::PosixInherited => defs && !word.starts_with('$'),
        Shell::Windows => !is_method_call(word),
    }
}

/// A separate `()` word (`f ()`) defines a function only where the POSIX lookahead allows one; the Windows reading
/// always holds it.
pub(super) fn separate_parens_define(shell: Shell, defs: bool) -> bool {
    match shell {
        Shell::Posix | Shell::PosixInherited => defs,
        Shell::Windows => true,
    }
}

/// True when some `()` (blanks allowed inside) in the command text is followed, after blanks, newlines and comments,
/// by something that opens a compound command (`{`, `(`, `((`, `[[`, `if`, `for`, `while`, `until`, `case`,
/// `select`) or by something this lookahead cannot read (a quote, an expansion, a backslash, a `#` glued to the
/// parentheses): only then may Bash take it for a function definition, and an undecided case stays held. Bash answers
/// every other form (`.X`, `;`, `|`, `&`, `)`, a plain word, the end of the text) with a syntax error.
pub(super) fn definition_possible(text: &str) -> bool {
    // Bash removes a backslash-newline pair before it reads anything, so `f(\` newline `)` and `f() \` newline `{`
    // still define; dropping the pairs first (everywhere, which can only make more text look like a definition) keeps
    // both held.
    let text = text.replace("\\\r\n", "").replace("\\\n", "");
    let chars: Vec<char> = text.chars().collect();
    let quoted = quoted_mask(&chars);
    let mut at = 0;
    while at < chars.len() {
        if chars[at] != '(' || quoted[at] {
            at += 1;
            continue;
        }
        let mut close = at + 1;
        while chars.get(close).is_some_and(|c| matches!(c, ' ' | '\t')) {
            close += 1;
        }
        if chars.get(close) != Some(&')') {
            at += 1;
            continue;
        }
        if opens_body(&chars, close + 1) {
            return true;
        }
        at = close + 1;
    }
    false
}

/// Which characters sit inside a single- or double-quoted string, so a `() {` inside a string (`"[guid]::NewGuid() { x }"`,
/// data) is not taken for a definition. Where the quoting cannot be followed with confidence (a quote left open at the
/// end, a here-document, `$'...'`, or a `$(` or backtick, which nest their own quoting) nothing is masked, which holds more, never less.
fn quoted_mask(chars: &[char]) -> Vec<bool> {
    let mut mask = vec![false; chars.len()];
    let (mut single, mut double, mut comment) = (false, false, false);
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if comment {
            comment = c != '\n';
        } else if single {
            mask[at] = true;
            single = c != '\'';
        } else if c == '\\' {
            mask[at] = double;
            if let Some(slot) = mask.get_mut(at + 1) {
                *slot = double;
            }
            at += 1;
        } else {
            mask[at] = double;
            let word_start = at == 0
                || chars[at - 1].is_whitespace()
                || matches!(chars[at - 1], ';' | '&' | '|' | '(' | ')');
            match c {
                '"' => double = !double,
                '\'' if !double => {
                    single = true;
                    mask[at] = true;
                }
                '#' if !double && word_start => comment = true,
                _ => {}
            }
        }
        at += 1;
    }
    let text: String = chars.iter().collect();
    let unmodelled = ["<<", "$'", "$\"", "$(", "`"]
        .iter()
        .any(|part| text.contains(part));
    if single || double || unmodelled {
        mask.fill(false);
    }
    mask
}

fn opens_body(chars: &[char], mut at: usize) -> bool {
    if chars.get(at) == Some(&'#') {
        return true;
    }
    loop {
        match chars.get(at) {
            Some(c) if c.is_whitespace() => at += 1,
            Some('#') => {
                while chars.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
            }
            _ => break,
        }
    }
    let Some(&first) = chars.get(at) else {
        return false;
    };
    if matches!(first, '{' | '(' | '\\' | '$' | '`' | '"' | '\'') {
        return true;
    }
    if matches!(first, ';' | '&' | '|' | ')' | '<' | '>') {
        return false;
    }
    let token: String = chars[at..]
        .iter()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')'))
        .collect();
    token.starts_with("[[")
        || matches!(
            token.as_str(),
            "if" | "for" | "while" | "until" | "case" | "select"
        )
}

/// A word that starts with a `$` expansion followed by `.Member` / `.Member(args)` segments (`$x.Name.ToString()`,
/// `$(date).Trim()`), or with `[Type]::Method(args)`, and ends with a call. Nothing else is a method call.
fn is_method_call(word: &str) -> bool {
    let b = word.as_bytes();
    let ident_end = |mut i: usize| {
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        i
    };
    // Balanced `( ... )` starting at `i` (b[i] == '('): returns the index after the closing parenthesis. The arguments
    // may not hold a quote, an expansion, a backtick or a brace, so nothing can hide inside them.
    let group_end = |i: usize| -> Option<usize> {
        let mut depth = 0usize;
        for (k, c) in b.iter().enumerate().skip(i) {
            match c {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(k + 1);
                    }
                }
                b'"' | b'\'' | b'$' | b'`' | b'{' | b'}' | b'[' | b']' | b'\\' | b';' | b'&'
                | b'|' => return None,
                _ => {}
            }
        }
        None
    };
    let mut i;
    if b.first() == Some(&b'$') {
        i = if b.get(1) == Some(&b'(') {
            // `$(...)` holds a command, so its text may use what the arguments may not; only plain words are accepted.
            let mut depth = 0usize;
            let mut end = None;
            for (k, c) in b.iter().enumerate().skip(1) {
                match c {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(k + 1);
                            break;
                        }
                    }
                    c if c.is_ascii_alphanumeric() || matches!(c, b' ' | b'_' | b'-' | b'.') => {}
                    _ => return false,
                }
            }
            match end {
                Some(e) => e,
                None => return false,
            }
        } else {
            let e = ident_end(1);
            if e == 1 {
                return false;
            }
            e
        };
    } else if b.first() == Some(&b'[') {
        let Some(close) = word.find("]::") else {
            return false;
        };
        let ty = &word[1..close];
        if ty.is_empty()
            || !ty
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        {
            return false;
        }
        let m = ident_end(close + 3);
        if m == close + 3 || b.get(m) != Some(&b'(') {
            return false;
        }
        let Some(e) = group_end(m) else {
            return false;
        };
        i = e;
    } else {
        return false;
    }
    let mut calls = usize::from(b.first() == Some(&b'['));
    while i < b.len() {
        if b[i] != b'.' {
            return false;
        }
        let m = ident_end(i + 1);
        if m == i + 1 {
            return false;
        }
        i = m;
        if b.get(i) == Some(&b'(') {
            let Some(e) = group_end(i) else {
                return false;
            };
            i = e;
            calls += 1;
        }
    }
    calls > 0 && b.last() == Some(&b')')
}

/// The text with every `(`, blanks or tabs, `)` written as `()`: Bash accepts `f( ) {` and `f ( ) {` as definitions,
/// and the word split would otherwise leave the name without its parentheses.
pub(super) fn collapse_parens(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        if chars[at] == '(' {
            let mut close = at + 1;
            while chars.get(close).is_some_and(|c| matches!(c, ' ' | '\t')) {
                close += 1;
            }
            if close > at + 1 && chars.get(close) == Some(&')') {
                out.push_str("()");
                at = close + 1;
                continue;
            }
        }
        out.push(chars[at]);
        at += 1;
    }
    out
}

/// The text as Bash reads it after line continuations: a backslash-newline pair is removed outside single quotes and
/// comments (inside double quotes too), and kept inside a single-quoted string; in a `#` comment the backslash alone is
/// dropped. Other escapes are
/// copied whole so an escaped quote or `#` does not change the state. Here-documents and `$(...)` are not followed; the
/// caller also reads the text as written and holds what either holds.
pub(super) fn join_continuations(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut single, mut double, mut comment) = (false, false, false);
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if comment {
            // A comment ends at its newline whatever precedes it; some tokenizers read a trailing backslash as a
            // continuation and would swallow the next line, so the backslash is replaced by a blank.
            let trailing = c == '\\' && matches!(chars.get(at + 1), Some('\n' | '\r'));
            out.push(if trailing { ' ' } else { c });
            comment = c != '\n';
            at += 1;
        } else if single {
            out.push(c);
            single = c != '\'';
            at += 1;
        } else if c == '\\' {
            match (chars.get(at + 1), chars.get(at + 2)) {
                (Some('\n'), _) => at += 2,
                (Some('\r'), Some('\n')) => at += 3,
                (Some(next), _) => {
                    out.push(c);
                    out.push(*next);
                    at += 2;
                }
                (None, _) => {
                    out.push(c);
                    at += 1;
                }
            }
        } else {
            // Whether `#` starts a comment depends on what Bash sees before it: the text with the removed pairs
            // already gone (`f\` newline `#(` is the word `f#(`, not a comment).
            let word_start = out
                .chars()
                .next_back()
                .is_none_or(|p| p.is_whitespace() || matches!(p, ';' | '&' | '|' | '(' | ')'));
            match c {
                '"' => double = !double,
                '\'' if !double => single = true,
                '#' if !double && word_start => comment = true,
                _ => {}
            }
            out.push(c);
            at += 1;
        }
    }
    out
}

/// Programs that only read a here-document as data (they do not run it as shell commands).
const DATA_CONSUMERS: [&str; 4] = ["cat", "python", "python3", "node"];

/// The text with its here-document body made harmless to the definition checks, but ONLY when the ENTIRE text is
/// exactly this template (after one trailing newline), and left untouched otherwise:
///
/// ```text
/// CONSUMER [-] [> PATH | >> PATH] <<[-]'WORD'      line 1, nothing before it
/// body lines, none equal to WORD
/// WORD                                              the last line, nothing after it
/// ```
///
/// CONSUMER is `cat`, `python`, `python3` or `node`; WORD is `[A-Za-z0-9_]+` in single or double quotes (a bare word
/// expands its body, so it is not accepted); PATH is `[A-Za-z0-9_./-]+`, not under `/dev/` or `/proc/` and without
/// `..`; the whole text has exactly one `<<` and no carriage return or NUL. A command before or after the
/// here-document, a continued line, a pipe, a substitution or any other argument fails the template and keeps the text
/// held. In the body `()` becomes `(_)`, quotes and backslashes become `_` and a leading `function`, `source`, `eval`
/// or `alias` gets a `_`, so script text being written is neither a definition nor an open quote; its words stay.
pub(super) fn neutralize_data_heredocs(text: &str) -> String {
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    if text.matches("<<").count() != 1 || text.contains(['\r', '\0']) {
        return text.to_owned();
    }
    let lines: Vec<&str> = trimmed.split('\n').collect();
    if lines.len() < 2 {
        return text.to_owned();
    }
    let Some((delimiter, strip_tabs)) = template_opener(lines[0]) else {
        return text.to_owned();
    };
    let is_end = |line: &str| {
        line == delimiter || (strip_tabs && line.trim_start_matches('\t') == delimiter)
    };
    let last = lines.len() - 1;
    let body = &lines[1..last];
    if !is_end(lines[last]) || body.iter().any(|line| is_end(line)) {
        return text.to_owned();
    }
    let mut out: Vec<String> = vec![lines[0].to_owned()];
    for body_line in body {
        let line = body_line
            .replace("()", "(_)")
            .replace(['\'', '"', '\\'], "_");
        let word = line.split_whitespace().next().unwrap_or("");
        out.push(
            if matches!(
                word,
                "function" | "eval" | "source" | "." | "alias" | "builtin"
            ) {
                format!("_{line}")
            } else {
                line
            },
        );
    }
    out.push(lines[last].to_owned());
    let mut joined = out.join("\n");
    if trimmed.len() != text.len() {
        joined.push('\n');
    }
    joined
}

/// `(delimiter, <<-)` when `line` is exactly the template's opener: a consumer word, optional `-`, optional output
/// redirections to plain paths, and one `<<[-]'WORD'`.
fn template_opener(line: &str) -> Option<(String, bool)> {
    let word = |text: &str| {
        !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let path = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
            && !text.starts_with("/dev/")
            && !text.starts_with("/proc/")
            && !text.contains("..")
    };
    let mut tokens = line.split(' ').filter(|t| !t.is_empty());
    if !DATA_CONSUMERS.contains(&tokens.next()?) {
        return None;
    }
    let mut delimiter = None;
    while let Some(token) = tokens.next() {
        if let Some(rest) = token.strip_prefix("<<") {
            let (rest, strip) = rest.strip_prefix('-').map_or((rest, false), |r| (r, true));
            let inner = rest
                .strip_prefix('\'')
                .and_then(|t| t.strip_suffix('\''))
                .or_else(|| rest.strip_prefix('"').and_then(|t| t.strip_suffix('"')))?;
            if delimiter.is_some() || !word(inner) {
                return None;
            }
            delimiter = Some((inner.to_owned(), strip));
        } else if token == "-" {
        } else {
            let target = token
                .strip_prefix(">>")
                .or_else(|| token.strip_prefix('>'))?;
            let target = if target.is_empty() {
                tokens.next()?
            } else {
                target
            };
            if !path(target) {
                return None;
            }
        }
    }
    delimiter
}
