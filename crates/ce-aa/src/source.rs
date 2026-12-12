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
    binaries: crate::BinaryAssets,
    binary_bytes: usize,
    working_directory: PathBuf,
}
impl SourceDocument {
    pub fn has_disable_section(&self) -> bool {
        let mut lexer = Lexer::default();
        self.text
            .lines()
            .any(|line| matches!(lexer.line(line), SourceLine::Section(false)))
    }
    pub fn load(source: &str, origin: SourceOrigin, working_directory: &Path) -> AaResult<Self> {
        Self::load_for_target(
            source,
            origin,
            working_directory,
            std::mem::size_of::<usize>(),
        )
    }
    /// Select architecture before opening any dependencies or evaluating Lua.
    pub fn load_for_target(
        source: &str,
        mut origin: SourceOrigin,
        working_directory: &Path,
        pointer_width: usize,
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
            binaries: crate::BinaryAssets::new(),
            binary_bytes: 0,
            working_directory: working_directory.to_owned(),
        };
        let mut stack = origin.path.iter().cloned().collect::<Vec<_>>();
        doc.append(
            source,
            &origin,
            working_directory,
            &[],
            &mut stack,
            pointer_width,
        )?;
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
    /// Binary dependencies are captured before Lua and keyed to immutable document lines.
    pub fn binary(&self, line: usize) -> Option<std::sync::Arc<[u8]>> {
        self.binaries.get(&line).cloned()
    }
    pub fn resolve_path(
        &self,
        line: usize,
        literal: &str,
        extension: Option<&str>,
    ) -> AaResult<PathBuf> {
        resolve_path(
            literal,
            &self.location(line).origin,
            &self.working_directory,
            extension,
        )
        .map_err(|e| self.diagnostic(Diagnostic { line, ..e }))
    }
    fn append(
        &mut self,
        source: &str,
        origin: &SourceOrigin,
        cwd: &Path,
        trace: &[SourceLocation],
        stack: &mut Vec<PathBuf>,
        pointer_width: usize,
    ) -> AaResult<()> {
        let depth = trace.len();
        let filtered = filter_architecture(source, pointer_width).map_err(|error| {
            MappedLine {
                location: SourceLocation {
                    origin: origin.clone(),
                    line: error.line,
                },
                trace: trace.to_vec(),
            }
            .diagnostic(error)
        })?;
        let mut lexer = Lexer::default();
        for (index, raw) in filtered.lines().enumerate() {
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
                    && text[..open].trim().eq_ignore_ascii_case("loadbinary")
                {
                    let bytes = (|| {
                        if !text.ends_with(')') {
                            return Err(Diagnostic::new(1, "loadbinary must end with ')'"));
                        }
                        let args = crate::syntax::arguments(&text[open + 1..text.len() - 1], 1)?;
                        if args.len() != 2 {
                            return Err(Diagnostic::new(
                                1,
                                "loadbinary expects an address and literal path",
                            ));
                        }
                        let path = resolve_path(&args[1], origin, cwd, None)?;
                        let mut bytes = Vec::new();
                        std::fs::File::open(&path)
                            .and_then(|f| {
                                f.take((crate::syntax::MAX_BYTES - self.binary_bytes + 1) as u64)
                                    .read_to_end(&mut bytes)
                            })
                            .map_err(|e| {
                                Diagnostic::new(1, format!("loadbinary {}: {e}", path.display()))
                            })?;
                        if self.binary_bytes + bytes.len() > crate::syntax::MAX_BYTES {
                            return Err(Diagnostic::new(
                                1,
                                "binary dependency snapshots exceed 16 MiB",
                            ));
                        }
                        Ok(bytes)
                    })()
                    .map_err(|e| mapped.diagnostic(e))?;
                    self.binary_bytes += bytes.len();
                    self.binaries.insert(self.lines.len() + 1, bytes.into());
                }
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
                        pointer_width,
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

fn resolve_path(
    literal: &str,
    origin: &SourceOrigin,
    cwd: &Path,
    extension: Option<&str>,
) -> AaResult<PathBuf> {
    let mut name = literal.trim();
    if name.starts_with(['\'', '"']) {
        if name.len() < 2 || name.as_bytes().first() != name.as_bytes().last() {
            return Err(Diagnostic::new(1, "unterminated dependency path"));
        }
        name = &name[1..name.len() - 1];
    }
    if name.is_empty() || name.contains('\0') {
        return Err(Diagnostic::new(1, "invalid dependency path"));
    }
    let mut path = PathBuf::from(name);
    if let Some(extension) = extension
        && path.extension().is_none_or(|s| s.is_empty())
    {
        path.set_extension(extension);
    }
    if !path.is_absolute() {
        path = origin
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .unwrap_or(cwd)
            .join(path);
    }
    Ok(std::fs::canonicalize(&path).unwrap_or(path))
}

/// Remove inactive architecture blocks without changing line positions.
/// Blocks are local to a source file and cannot straddle ENABLE/DISABLE.
pub fn filter_architecture(source: &str, pointer_width: usize) -> AaResult<String> {
    if !matches!(pointer_width, 4 | 8) {
        return Err(Diagnostic::new(1, "target pointer width must be 4 or 8"));
    }
    if source.len() > MAX_SOURCE {
        return Err(Diagnostic::new(1, "script exceeds 1 MiB"));
    }
    let mut lexer = Lexer::default();
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut output = String::new();
    for (index, raw) in source.lines().enumerate() {
        let line = index + 1;
        let kind = lexer.line(raw);
        let marker = match &kind {
            SourceLine::Asm(text) => match text.trim().to_ascii_lowercase().as_str() {
                "[32-bit]" => Some((4, true)),
                "[64-bit]" => Some((8, true)),
                "[/32-bit]" => Some((4, false)),
                "[/64-bit]" => Some((8, false)),
                _ => None,
            },
            _ => None,
        };
        if let Some((width, opening)) = marker {
            if opening {
                if blocks.len() == MAX_DEPTH {
                    return Err(Diagnostic::new(line, "architecture nesting exceeds 32"));
                }
                blocks.push((width, line));
            } else if blocks.pop().is_none_or(|(expected, _)| expected != width) {
                return Err(Diagnostic::new(
                    line,
                    "unmatched or crossed architecture block",
                ));
            }
        } else {
            if matches!(kind, SourceLine::Section(_)) && !blocks.is_empty() {
                return Err(Diagnostic::new(
                    line,
                    "architecture blocks cannot cross sections",
                ));
            }
            if blocks.iter().all(|(width, _)| *width == pointer_width) {
                output.push_str(raw);
            }
        }
        output.push('\n');
    }
    if let Some((_, line)) = blocks.last() {
        return Err(Diagnostic::new(*line, "unclosed architecture block"));
    }
    Ok(output)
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
            } else if c == '(' && visible.trim().eq_ignore_ascii_case("luacall") {
                // Lua owns every remaining character, including braces, quotes and comments.
                visible.push(c);
                visible.extend(chars);
                return SourceLine::Asm(visible);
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

/// Visible assembly for each source line, with one shared comment/language state.
pub fn assembly_lines(source: &str) -> Vec<Option<String>> {
    let mut lexer = Lexer::default();
    source
        .lines()
        .map(|line| match lexer.line(line) {
            SourceLine::Asm(visible) => Some(visible),
            _ => None,
        })
        .collect()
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
    fn architecture_filters_dependencies_and_preserves_locations() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("selected.cea"),
            "[64-BIT]\n10000:\ndb 64\n[/64-BIT]",
        )
        .unwrap();
        let source = "[32-BIT]\ninclude(missing)\n{$lua}\nerror('inactive')\n{$asm}\n[/32-BIT]\n[64-BIT]\ninclude(selected)\n[/64-BIT]";
        let doc = SourceDocument::load_for_target(
            source,
            SourceOrigin::file(dir.path().join("root.cea")),
            dir.path(),
            8,
        )
        .unwrap();
        assert!(!doc.text.contains("missing"));
        assert!(!doc.text.contains("error"));
        let line = doc.text.lines().position(|s| s == "db 64").unwrap() + 1;
        let diagnostic = doc.diagnostic(Diagnostic::new(line, "test"));
        assert_eq!(diagnostic.line, 3);
        assert_eq!(diagnostic.include_trace[0].line, 8);
        assert!(
            diagnostic
                .origin
                .unwrap()
                .path
                .unwrap()
                .ends_with("selected.cea")
        );
        assert!(
            SourceDocument::load_for_target(source, SourceOrigin::default(), dir.path(), 4)
                .is_err()
        );
    }
    #[test]
    fn architecture_rejects_unbalanced_crossed_and_cross_section_blocks() {
        for source in [
            "[32-BIT]",
            "[/64-BIT]",
            "[32-BIT]\n[/64-BIT]",
            "[32-BIT]\n[DISABLE]\n[/32-BIT]",
        ] {
            assert!(filter_architecture(source, 8).is_err(), "{source}");
        }
        assert!(
            filter_architecture(&"[64-BIT]\n".repeat(33), 8)
                .unwrap_err()
                .message
                .contains("32")
        );
        let source = "[64-BIT]\n[32-BIT]\nnever\n[/32-BIT]\nselected\n[/64-BIT]";
        assert_eq!(
            filter_architecture(source, 8).unwrap(),
            "\n\n\n\nselected\n\n"
        );
        assert_eq!(filter_architecture(source, 4).unwrap(), "\n".repeat(6));
        assert!(
            filter_architecture("{$lua}\nlocal s = [[\n[32-BIT]\n]]\n{$asm}", 8)
                .unwrap()
                .contains("[32-BIT]")
        );
    }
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
