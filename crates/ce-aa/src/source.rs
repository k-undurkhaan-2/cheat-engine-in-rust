use crate::{Diagnostic, syntax::AaResult};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) const MAX_SOURCE: usize = 1024 * 1024;
const MAX_DEPTH: usize = 32;

/// File context is runtime-only; it is never serialized into a cheat table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceOrigin {
    pub path: Option<PathBuf>,
    pub record_id: Option<u32>,
}
impl SourceOrigin {
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            record_id: None,
        }
    }
    pub fn table(path: impl Into<PathBuf>, record_id: u32) -> Self {
        Self {
            path: Some(path.into()),
            record_id: Some(record_id),
        }
    }
}
impl std::fmt::Display for SourceOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{}", path.display())?;
        } else {
            write!(f, "<text>")?;
        }
        if let Some(id) = self.record_id {
            write!(f, " (CT {id})")?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    pub origin: SourceOrigin,
    pub line: usize,
}
#[derive(Clone, Debug)]
struct MappedLine {
    location: SourceLocation,
    trace: Vec<SourceLocation>,
}
impl MappedLine {
    fn diagnostic(&self, mut error: Diagnostic) -> Diagnostic {
        error.line = self.location.line;
        error.origin =
            (self.location.origin != SourceOrigin::default()).then(|| self.location.origin.clone());
        error.include_trace.clone_from(&self.trace);
        error
    }
}

/// An immutable snapshot of both sections and their static include dependencies.
#[derive(Clone, Debug)]
pub struct SourceDocument {
    pub original: String,
    pub origin: SourceOrigin,
    pub text: String,
    lines: Vec<MappedLine>,
}
impl SourceDocument {
    pub fn has_disable_section(&self) -> bool {
        let mut lexer = Lexer::default();
        self.text
            .lines()
            .any(|line| matches!(lexer.line(line), SourceLine::Section(false)))
    }
    pub fn load(
        source: &str,
        mut origin: SourceOrigin,
        working_directory: &Path,
    ) -> AaResult<Self> {
        if let Some(path) = &origin.path {
            let path = if path.is_absolute() {
                path.clone()
            } else {
                working_directory.join(path)
            };
            origin.path = Some(std::fs::canonicalize(&path).unwrap_or(path));
        }
        let mut doc = Self {
            original: source.into(),
            origin: origin.clone(),
            text: String::new(),
            lines: Vec::new(),
        };
        let mut stack = origin.path.iter().cloned().collect::<Vec<_>>();
        doc.append(source, &origin, working_directory, &[], &mut stack, 0)?;
        Ok(doc)
    }
    pub fn diagnostic(&self, error: Diagnostic) -> Diagnostic {
        self.lines
            .get(error.line.saturating_sub(1))
            .map_or_else(|| error.clone(), |line| line.diagnostic(error.clone()))
    }
    pub fn location(&self, line: usize) -> SourceLocation {
        self.lines
            .get(line.saturating_sub(1))
            .map(|l| l.location.clone())
            .unwrap_or(SourceLocation {
                origin: self.origin.clone(),
                line,
            })
    }
    fn append(
        &mut self,
        source: &str,
        origin: &SourceOrigin,
        cwd: &Path,
        trace: &[SourceLocation],
        stack: &mut Vec<PathBuf>,
        depth: usize,
    ) -> AaResult<()> {
        let mut lexer = Lexer::default();
        for (index, raw) in source.lines().enumerate() {
            let mapped = MappedLine {
                location: SourceLocation {
                    origin: origin.clone(),
                    line: index + 1,
                },
                trace: trace.to_vec(),
            };
            if source.len() > MAX_SOURCE || self.text.len() + raw.len() + 1 > MAX_SOURCE {
                return Err(mapped.diagnostic(Diagnostic::new(1, "expanded script exceeds 1 MiB")));
            }
            let kind = lexer.line(raw);
            if depth > 0 && matches!(kind, SourceLine::Section(_) | SourceLine::Mode(_)) {
                return Err(mapped.diagnostic(Diagnostic::new(
                    1,
                    "include fragments cannot contain sections or language markers",
                )));
            }
            let text = match &kind {
                SourceLine::Asm(text) => text.as_str(),
                _ => raw,
            };
            if let SourceLine::Asm(text) = &kind {
                let text = text.trim();
                if let Some(open) = text.find('(')
                    && text[..open].trim().eq_ignore_ascii_case("include")
                {
                    let expand = (|| {
                        if !text.ends_with(')') {
                            return Err(Diagnostic::new(1, "include must end with ')'"));
                        }
                        let args = crate::syntax::arguments(&text[open + 1..text.len() - 1], 1)?;
                        if args.len() != 1 {
                            return Err(Diagnostic::new(1, "include expects one literal path"));
                        }
                        let mut name = args[0].as_str();
                        if name.starts_with(['\'', '"']) {
                            name = &name[1..name.len() - 1];
                        }
                        if name.is_empty() || name.contains('\0') {
                            return Err(Diagnostic::new(1, "invalid include path"));
                        }
                        let mut path = PathBuf::from(name);
                        if path.extension().is_none_or(|s| s.is_empty()) {
                            path.set_extension("cea");
                        }
                        if !path.is_absolute() {
                            path = origin
                                .path
                                .as_ref()
                                .and_then(|p| p.parent())
                                .unwrap_or(cwd)
                                .join(path);
                        }
                        let path = std::fs::canonicalize(&path).map_err(|e| {
                            Diagnostic::new(1, format!("include {}: {e}", path.display()))
                        })?;
                        if depth >= MAX_DEPTH {
                            return Err(Diagnostic::new(1, "include nesting exceeds 32"));
                        }
                        if stack.iter().any(|p| {
                            p.to_string_lossy()
                                .eq_ignore_ascii_case(&path.to_string_lossy())
                        }) {
                            return Err(Diagnostic::new(
                                1,
                                format!("include cycle: {}", path.display()),
                            ));
                        }
                        let mut content = String::new();
                        std::fs::File::open(&path)
                            .and_then(|f| {
                                f.take((MAX_SOURCE + 1) as u64).read_to_string(&mut content)
                            })
                            .map_err(|e| {
                                Diagnostic::new(1, format!("include {}: {e}", path.display()))
                            })?;
                        if content.len() > MAX_SOURCE {
                            return Err(Diagnostic::new(1, "include exceeds 1 MiB"));
                        }
                        Ok((path, content))
                    })()
                    .map_err(|e| mapped.diagnostic(e))?;
                    let (path, content) = expand;
                    let mut nested_trace = trace.to_vec();
                    nested_trace.push(mapped.location.clone());
                    // Preserve an include site even for an empty file.
                    self.text.push('\n');
                    self.lines.push(mapped);
                    stack.push(path.clone());
                    self.append(
                        &content,
                        &SourceOrigin::file(path),
                        cwd,
                        &nested_trace,
                        stack,
                        depth + 1,
                    )?;
                    stack.pop();
                    continue;
                }
            }
            self.text.push_str(text);
            self.text.push('\n');
            self.lines.push(mapped);
        }
        if lexer.comment {
            let line = MappedLine {
                location: SourceLocation {
                    origin: origin.clone(),
                    line: source.lines().count().max(1),
                },
                trace: trace.to_vec(),
            };
            return Err(line.diagnostic(Diagnostic::new(1, "unterminated comment")));
        }
        Ok(())
    }
}

pub(crate) enum SourceLine {
    Asm(String),
    Lua,
    Mode(bool),
    Section(bool),
}
#[derive(Default)]
pub(crate) struct Lexer {
    comment: bool,
    lua: bool,
    long: Option<usize>,
    quote: Option<u8>,
}
impl Lexer {
    pub(crate) fn line(&mut self, raw: &str) -> SourceLine {
        if self.lua {
            if self.long.is_none()
                && self.quote.is_none()
                && let Some(marker) = self.marker(raw.trim())
            {
                return marker;
            }
            self.scan_lua(raw.as_bytes());
            return SourceLine::Lua;
        }
        let mut visible = String::new();
        let mut quote = None;
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if self.comment {
                if c == '}' {
                    self.comment = false;
                    visible.push(' ');
                }
                continue;
            }
            if let Some(q) = quote {
                visible.push(c);
                if c == q {
                    quote = None;
                }
            } else if c == ';' || (c == '/' && chars.peek() == Some(&'/')) {
                break;
            } else if c == '{' && chars.peek() != Some(&'$') {
                self.comment = true;
                visible.push(' ');
            } else {
                visible.push(c);
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
            }
        }
        self.marker(visible.trim())
            .unwrap_or(SourceLine::Asm(visible))
    }
    fn marker(&mut self, text: &str) -> Option<SourceLine> {
        match text.to_ascii_lowercase().as_str() {
            "{$lua}" => {
                self.lua = true;
                Some(SourceLine::Mode(true))
            }
            "{$asm}" => {
                self.lua = false;
                Some(SourceLine::Mode(false))
            }
            "[enable]" => Some(SourceLine::Section(true)),
            "[disable]" => Some(SourceLine::Section(false)),
            _ => None,
        }
    }
    fn scan_lua(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if let Some(n) = self.long {
                if bytes[i] == b']'
                    && bytes
                        .get(i + 1..i + 1 + n)
                        .is_some_and(|s| s.iter().all(|b| *b == b'='))
                    && bytes.get(i + n + 1) == Some(&b']')
                {
                    self.long = None;
                    i += n + 2;
                } else {
                    i += 1;
                }
            } else if let Some(q) = self.quote {
                if bytes[i] == b'\\' {
                    i += 2;
                } else {
                    if bytes[i] == q {
                        self.quote = None;
                    }
                    i += 1;
                }
            } else {
                let comment = bytes.get(i..i + 2) == Some(b"--");
                let start = i + if comment { 2 } else { 0 };
                if bytes.get(start) == Some(&b'[') {
                    let mut end = start + 1;
                    while bytes.get(end) == Some(&b'=') {
                        end += 1;
                    }
                    if bytes.get(end) == Some(&b'[') {
                        self.long = Some(end - start - 1);
                        i = end + 1;
                        continue;
                    }
                }
                if comment {
                    break;
                }
                if matches!(bytes[i], b'\'' | b'"') {
                    self.quote = Some(bytes[i]);
                }
                i += 1;
            }
        }
    }
}

/// Mode markers outside comments and Lua strings, retaining input line positions.
pub fn language_markers(source: &str) -> Vec<Option<bool>> {
    let mut lexer = Lexer::default();
    source
        .lines()
        .map(|s| match lexer.line(s) {
            SourceLine::Mode(lua) => Some(lua),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_includes_snapshot_both_sections_and_map_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("fragments")).unwrap();
        std::fs::write(dir.path().join("fragments/one.cea"), "include(two)\n").unwrap();
        std::fs::write(dir.path().join("fragments/two.cea"), "10000:\ndb 2\n").unwrap();
        let source = "[ENABLE]\ninclude(\"fragments/one\")\n[DISABLE]\ninclude(fragments/two)";
        let doc = SourceDocument::load(
            source,
            SourceOrigin::file(dir.path().join("root.cea")),
            Path::new("C:/unrelated"),
        )
        .unwrap();
        let index = doc.text.lines().position(|s| s == "db 2").unwrap();
        let error = doc.diagnostic(Diagnostic::new(index + 1, "test"));
        assert_eq!(error.line, 2);
        assert!(error.origin.unwrap().path.unwrap().ends_with("two.cea"));
        assert_eq!(error.include_trace.len(), 2);
        std::fs::remove_file(dir.path().join("fragments/two.cea")).unwrap();
        assert!(crate::section(&doc.text, false).unwrap().contains("db 2"));
    }
    #[test]
    fn fragments_reject_modes_sections_cycles_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        for content in ["[ENABLE]", "{$lua}", "{$asm}", "include(bad)"] {
            std::fs::write(dir.path().join("bad.cea"), content).unwrap();
            let error = SourceDocument::load("include(bad)", SourceOrigin::default(), dir.path())
                .unwrap_err();
            assert!(error.to_string().contains("include"));
        }
        assert!(
            SourceDocument::load("include(missing)", SourceOrigin::default(), dir.path())
                .unwrap_err()
                .message
                .contains("missing")
        );
    }
    #[test]
    fn comments_and_lua_strings_do_not_include_or_switch_sections() {
        let source = "{include(missing)}\n// include(missing)\n[ENABLE]\n{$lua}\nlocal text = [=[\n{$asm}\n[DISABLE]\ninclude(missing)\n]=]\n--[=[\n{$asm}\n]=]\nreturn nil\n{$asm}\n10000:\ndb 'include(missing)'\n[DISABLE]\n10000:\ndb 90";
        let doc = SourceDocument::load(source, SourceOrigin::default(), Path::new(".")).unwrap();
        let enabled = crate::section(&doc.text, true).unwrap();
        assert!(enabled.contains("local text"));
        assert!(!enabled.contains("db 90"));
        assert_eq!(
            language_markers(&enabled)
                .iter()
                .filter(|m| m.is_some())
                .count(),
            2
        );
    }
    #[test]
    fn include_depth_and_expanded_size_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..33 {
            std::fs::write(
                dir.path().join(format!("f{i}.cea")),
                format!("include(f{})", i + 1),
            )
            .unwrap();
        }
        std::fs::write(dir.path().join("f33.cea"), "db 1").unwrap();
        assert!(
            SourceDocument::load("include(f0)", SourceOrigin::default(), dir.path())
                .unwrap_err()
                .message
                .contains("32")
        );
        std::fs::write(dir.path().join("big.cea"), "db 1\n".repeat(120_000)).unwrap();
        assert!(
            SourceDocument::load(
                "include(big)\ninclude(big)",
                SourceOrigin::default(),
                dir.path()
            )
            .unwrap_err()
            .message
            .contains("1 MiB")
        );
    }
}
