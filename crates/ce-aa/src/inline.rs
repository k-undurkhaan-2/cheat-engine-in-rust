use crate::{Diagnostic, syntax::AaResult};

/// Parse a single luacall without interpreting Lua strings or comments as AA.
pub fn inline_lua(text: &str, line: usize) -> AaResult<Option<&str>> {
    let text = text.trim();
    let Some(open) = text.find('(') else {
        return Ok(None);
    };
    if !text[..open].trim().eq_ignore_ascii_case("luacall") {
        return Ok(None);
    }
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut quote = None;
    let mut long = None;
    let mut i = open + 1;
    while i < bytes.len() {
        if let Some(n) = long {
            if bytes[i] == b']'
                && bytes
                    .get(i + 1..i + 1 + n)
                    .is_some_and(|s| s.iter().all(|b| *b == b'='))
                && bytes.get(i + n + 1) == Some(&b']')
            {
                long = None;
                i += n + 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        let comment = bytes.get(i..i + 2) == Some(b"--");
        let start = i + if comment { 2 } else { 0 };
        if bytes.get(start) == Some(&b'[') {
            let mut end = start + 1;
            while bytes.get(end) == Some(&b'=') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'[') {
                long = Some(end - start - 1);
                i = end + 1;
                continue;
            }
        }
        if comment {
            break;
        }
        match bytes[i] {
            b'\'' | b'"' => quote = Some(bytes[i]),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    let tail = text[i + 1..].trim();
                    if !tail.is_empty()
                        && !["--", "//", ";"]
                            .iter()
                            .any(|prefix| tail.starts_with(prefix))
                    {
                        return Err(Diagnostic::new(line, "unexpected text after luacall"));
                    }
                    return Ok(Some(&text[open + 1..i]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(Diagnostic::new(
        line,
        "unbalanced luacall; its closing ')' must precede a line comment",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_strings_tables_and_comments_preserve_lua_payload() {
        for code in [
            "f(g(1), {a=';{}//'})",
            "f(\"escaped \\\" )\")",
            "f([=[)]=]) --[=[ ) ]=]",
            "--[[ ) ]] f()",
        ] {
            let source = format!("luacall({code}) -- tail");
            assert_eq!(inline_lua(&source, 7).unwrap(), Some(code));
        }
        for source in [
            "luacall(f() -- )",
            "luacall('unterminated)",
            "luacall(f()) junk",
            "luacall([=[)])",
        ] {
            assert_eq!(inline_lua(source, 7).unwrap_err().line, 7);
        }
    }
}
