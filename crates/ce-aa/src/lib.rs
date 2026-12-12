mod backend;
mod engine;
mod execution;
pub use execution::{
    AaExecutor, ExecutionInfo, ExecutionKind, ExecutionProgress, ExecutionSource, ExecutionState,
    ExportSymbol, LibraryInfo, UnsupportedExecutor, library_argument,
};
mod inline;
pub use inline::inline_lua;
mod planner;
mod relocate;
mod script;
mod source;
pub use script::{BinaryAssets, PreparedScript};
mod structure;
mod syntax;
pub use engine::*;
pub use source::{
    SourceDocument, SourceLocation, SourceOrigin, assembly_lines, filter_architecture,
    language_markers,
};
pub use syntax::section;
#[cfg(test)]
mod barrier_tests;
#[cfg(test)]
mod binary_tests;
#[cfg(test)]
mod execution_tests;
#[cfg(test)]
mod phase7_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod thread_tests;
pub use backend::{AssemblyOutput, SourcePosition, assemble, assemble_with_map};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub column: usize,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SourceOrigin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_trace: Vec<SourceLocation>,
}
impl Diagnostic {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            column: 1,
            message: message.into(),
            origin: None,
            include_trace: Vec::new(),
        }
    }
}
impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AA ")?;
        if let Some(origin) = &self.origin {
            write!(f, "{origin}:")?;
        }
        write!(f, "{}:{}: {}", self.line, self.column, self.message)?;
        for location in self.include_trace.iter().rev() {
            write!(f, "\n  included from {}:{}", location.origin, location.line)?;
        }
        Ok(())
    }
}
impl std::error::Error for Diagnostic {}
