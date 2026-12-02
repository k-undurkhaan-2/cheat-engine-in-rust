mod backend;
mod engine;
mod planner;
mod syntax;
pub use engine::*;
pub use syntax::section;
#[cfg(test)]
mod tests;
pub use backend::{AssemblyOutput, SourcePosition, assemble, assemble_with_map};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub column: usize,
    pub message: String,
}
impl Diagnostic {
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            column: 1,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AA {}:{}: {}", self.line, self.column, self.message)
    }
}
impl std::error::Error for Diagnostic {}
