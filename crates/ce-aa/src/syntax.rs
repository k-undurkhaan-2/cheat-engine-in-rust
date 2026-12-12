use crate::Diagnostic;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub type AaResult<T> = Result<T, Diagnostic>;

/// Select a section without executing it. Blanked lines preserve source locations.
/// Text preceding [ENABLE] belongs to both sections, including its language mode.
pub fn section(source: &str, enable: bool) -> AaResult<String> {
    if source.len() > 1024 * 1024 {
        return Err(Diagnostic::new(1, "script exceeds 1 MiB"));
    }
    let mut out = String::new();
    let mut current = None;
    let mut seen = BTreeSet::new();
    let mut language = "";
    let mut lexer = crate::source::Lexer::default();
    for (index, line) in source.lines().enumerate() {
        let kind = lexer.line(line);
        let marker = match kind {
            crate::source::SourceLine::Section(enable) => Some(enable),
            _ => None,
        };
        if let Some(marker) = marker {
            if !seen.insert(marker) {
                return Err(Diagnostic::new(index + 1, "duplicate section"));
            }
            current = Some(marker);
            if marker == enable {
                out.push_str(language);
            }
        } else if current.is_none_or(|value| value == enable) {
            out.push_str(line);
        }
        if let crate::source::SourceLine::Mode(lua) = kind {
            language = if lua { "{$lua}" } else { "{$asm}" };
        }
        out.push('\n');
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub(crate) struct Line {
    pub number: usize,
    pub kind: Kind,
}
#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Directive(String, Vec<String>),
    Origin(String),
    Instruction(String),
    Data(usize, String),
}
#[derive(Default)]
pub(crate) struct Parsed {
    pub lines: Vec<Line>,
    pub defines: BTreeMap<String, String>,
    pub labels: BTreeSet<String>,
    pub constants: BTreeMap<String, (u64, usize)>,
    pub ambiguous: BTreeSet<String>,
}
pub(crate) fn identifier(s: &str, line: usize) -> AaResult<String> {
    let s = s.trim();
    if s.is_empty()
        || s.len() > 256
        || !s.split('.').all(|part| {
            !part.is_empty()
                && part.chars().enumerate().all(|(i, c)| {
                    c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
                })
        })
    {
        return Err(Diagnostic::new(line, format!("invalid symbol name: {s}")));
    }
    Ok(s.to_ascii_lowercase())
}

pub(crate) fn arguments(s: &str, line: usize) -> AaResult<Vec<String>> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut depth = 0;
    let mut quote = None;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else {
            match c {
                '\'' | '"' => quote = Some(c),
                '(' | '[' => depth += 1,
                ')' | ']' => {
                    depth -= 1;
                    if depth < 0 {
                        break;
                    }
                }
                ',' if depth == 0 => {
                    result.push(s[start..i].trim().to_owned());
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    if depth != 0 || quote.is_some() {
        return Err(Diagnostic::new(line, "unbalanced directive arguments"));
    }
    result.push(s[start..].trim().to_owned());
    if result.iter().any(String::is_empty) {
        return Err(Diagnostic::new(line, "empty directive argument"));
    }
    Ok(result)
}

pub(crate) fn parse(source: &str) -> AaResult<Parsed> {
    if source.len() > crate::source::MAX_SOURCE {
        return Err(Diagnostic::new(1, "expanded script exceeds 1 MiB"));
    }
    let structures = crate::structure::extract(source)?;
    let source = structures.text.as_str();
    let mut out = Parsed {
        constants: structures.constants,
        ambiguous: structures.ambiguous,
        ..Parsed::default()
    };
    let mut comment = false;
    let mut declarations: BTreeSet<_> = out
        .constants
        .keys()
        .chain(&out.ambiguous)
        .cloned()
        .collect();
    let mut global_declarations = BTreeSet::new();
    for (index, source_line) in source.lines().enumerate() {
        let number = index + 1;
        let mut text = String::new();
        let mut quote = None;
        let mut chars = source_line.chars().peekable();
        while let Some(c) = chars.next() {
            if comment {
                if c == '}' {
                    comment = false;
                }
                continue;
            }
            if let Some(q) = quote {
                text.push(c);
                if c == q {
                    quote = None;
                }
            } else if (c == '/' && chars.peek() == Some(&'/')) || c == ';' {
                break;
            } else if c == '{' {
                if chars.peek() == Some(&'$') {
                    return Err(Diagnostic::new(
                        number,
                        "mixed Lua must be expanded by the Lua runtime",
                    ));
                }
                comment = true;
            } else {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                text.push(c);
            }
        }
        if quote.is_some() {
            return Err(Diagnostic::new(number, "unterminated string"));
        }
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let kind = if let Some(name) = text.strip_suffix(':') {
            Kind::Origin(name.trim().to_owned())
        } else if let Some(open) = text.find('(').filter(|&i| {
            !text[..i].trim().contains(char::is_whitespace)
                && !matches!(
                    text[..i].trim().to_ascii_lowercase().as_str(),
                    "db" | "dw" | "dd" | "dq" | "nop"
                )
                && !(text[..i].trim().eq_ignore_ascii_case("align")
                    && ["(int)", "(float)", "(double)"]
                        .iter()
                        .any(|cast| text[i..].to_ascii_lowercase().starts_with(cast)))
        }) {
            if !text.ends_with(')') {
                return Err(Diagnostic::new(number, "directive must end with ')'"));
            }
            let name = text[..open].trim().to_ascii_lowercase();
            let args = arguments(&text[open + 1..text.len() - 1], number)?;
            let expected = match name.as_str() {
                "define" | "assert" | "aobscan" | "readmem" | "fullaccess" | "loadbinary" => 2..=2,
                "alloc" | "globalalloc" => 2..=3,
                "align" | "createthreadandwait" => 1..=2,
                "reassemble" | "createthread" => 1..=1,
                "include" => {
                    return Err(Diagnostic::new(
                        number,
                        "include must be expanded from a static source document, not generated by Lua",
                    ));
                }
                "aobscanmodule" => 3..=3,
                "aobscanregion" => 4..=4,
                "label" | "dealloc" | "registersymbol" | "unregistersymbol" => 1..=1,
                _ => {
                    return Err(Diagnostic::new(
                        number,
                        format!("unsupported AA directive: {name}"),
                    ));
                }
            };
            if !expected.contains(&args.len()) {
                return Err(Diagnostic::new(
                    number,
                    format!("wrong argument count for {name}"),
                ));
            }
            if matches!(
                name.as_str(),
                "define"
                    | "label"
                    | "alloc"
                    | "globalalloc"
                    | "aobscan"
                    | "aobscanmodule"
                    | "aobscanregion"
            ) {
                let key = identifier(&args[0], number)?;
                if !declarations.insert(key.clone())
                    && !(name == "globalalloc" && global_declarations.contains(&key))
                {
                    return Err(Diagnostic::new(number, format!("duplicate symbol: {key}")));
                }
                if name == "globalalloc" {
                    global_declarations.insert(key.clone());
                }
                if name == "define" {
                    out.defines.insert(key, args[1].clone());
                    continue;
                }
                if name == "label" {
                    out.labels.insert(key);
                    continue;
                }
            }
            Kind::Directive(name, args)
        } else {
            let (op, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
            match op.to_ascii_lowercase().as_str() {
                "db" => Kind::Data(1, rest.into()),
                "dw" => Kind::Data(2, rest.into()),
                "dd" => Kind::Data(4, rest.into()),
                "dq" => Kind::Data(8, rest.into()),
                "nop" if !rest.is_empty() => Kind::Directive("nops".into(), vec![rest.into()]),
                "align" => {
                    let args: Vec<_> = rest.split_whitespace().map(str::to_owned).collect();
                    if !(1..=2).contains(&args.len()) {
                        return Err(Diagnostic::new(
                            number,
                            "align expects a boundary and optional fill byte",
                        ));
                    }
                    Kind::Directive("align".into(), args)
                }
                _ => Kind::Instruction(text.into()),
            }
        };
        out.lines.push(Line { number, kind });
    }
    if comment {
        return Err(Diagnostic::new(
            source.lines().count(),
            "unterminated comment",
        ));
    }
    Ok(out)
}

pub(crate) fn expand(
    text: &str,
    defines: &BTreeMap<String, String>,
    line: usize,
) -> AaResult<String> {
    let mut text = text.to_owned();
    for _ in 0..32 {
        let mut out = String::new();
        let mut changed = false;
        for token in tokens(&text) {
            if let Some(value) = defines.get(&token.to_ascii_lowercase()) {
                out.push_str(value);
                changed = true;
            } else {
                out.push_str(token);
            }
        }
        if out.len() > 1024 * 1024 {
            return Err(Diagnostic::new(line, "define expansion exceeds limit"));
        }
        if !changed {
            return Ok(out);
        }
        text = out;
    }
    Err(Diagnostic::new(line, "recursive define expansion"))
}

/// Tokenize without splitting quoted module names or byte strings.
pub(crate) fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let start = cursor;
        let c = text[cursor..].chars().next().unwrap();
        cursor += c.len_utf8();
        if c == '\'' || c == '"' {
            while cursor < text.len() {
                let n = text[cursor..].chars().next().unwrap();
                cursor += n.len_utf8();
                if n == c {
                    break;
                }
            }
            if c == '"' && text.as_bytes().get(cursor) == Some(&b'.') {
                cursor += 1;
                while cursor < text.len()
                    && (text.as_bytes()[cursor].is_ascii_alphanumeric()
                        || matches!(text.as_bytes()[cursor], b'_' | b'.'))
                {
                    cursor += 1;
                }
            }
        } else if c.is_ascii_alphanumeric() || matches!(c, '_' | '#' | '$') {
            while cursor < text.len() {
                let n = text.as_bytes()[cursor];
                if !n.is_ascii_alphanumeric() && !matches!(n, b'_' | b'.') {
                    break;
                }
                cursor += 1;
            }
        }
        out.push(&text[start..cursor]);
    }
    out
}

pub(crate) fn number(text: &str, decimal: bool, line: usize) -> AaResult<u64> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if let Some(v) = lower.strip_prefix("(float)") {
        return v
            .trim()
            .parse::<f32>()
            .map(|f| u64::from(f.to_bits()))
            .map_err(|_| Diagnostic::new(line, "invalid float"));
    }
    if let Some(v) = lower.strip_prefix("(double)") {
        return v
            .trim()
            .parse::<f64>()
            .map(f64::to_bits)
            .map_err(|_| Diagnostic::new(line, "invalid double"));
    }
    let (text, radix) = if let Some(v) = lower
        .strip_prefix("(int)")
        .or_else(|| lower.strip_prefix('#'))
    {
        (v.trim(), 10)
    } else if let Some(v) = lower.strip_prefix('$').or_else(|| lower.strip_prefix("0x")) {
        (v, 16)
    } else {
        (lower.as_str(), if decimal { 10 } else { 16 })
    };
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |v| (true, v));
    u64::from_str_radix(text, radix)
        .map(|v| if negative { 0u64.wrapping_sub(v) } else { v })
        .map_err(|_| Diagnostic::new(line, format!("invalid number: {text}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_preserves_lines() {
        let source = "//common\n[ENABLE]\ndb 1\n[DISABLE]\ndb 2";
        assert_eq!(section(source, false).unwrap(), "//common\n\n\n\ndb 2\n");
    }
    #[test]
    fn numbers_and_rejections() {
        assert_eq!(number("123", false, 1).unwrap(), 0x123);
        assert_eq!(number("512", true, 1).unwrap(), 512);
        assert_eq!(number("(int)123", false, 1).unwrap(), 123);
        assert_eq!(
            number("(float)1.5", false, 1).unwrap(),
            1.5f32.to_bits() as u64
        );
        assert!(parse("label(a)\nalloc(a,10)").is_err());
        assert!(parse("createthread(a)").is_ok());
        assert!(parse("createthread()").is_err());
        assert!(
            expand(
                "a",
                &BTreeMap::from([("a".into(), "b".into()), ("b".into(), "a".into())]),
                1
            )
            .is_err()
        );
    }
}
