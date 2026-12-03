pub mod address;
pub mod memory;
pub mod pointer;
pub mod regions;
pub mod runtime;
pub mod scan;
mod scan_float;
pub mod snapshot;
pub mod table;
mod table_batch;
pub mod value;
#[cfg(windows)]
pub mod windows;

pub use address::{AddressExpr, Symbols};
pub use memory::*;
pub use pointer::*;
pub use regions::*;
pub use runtime::*;
pub use scan::*;
pub use snapshot::*;
pub use table::*;
pub use table_batch::*;
pub use value::*;
#[cfg(windows)]
pub use windows::ProcessSession;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error(
        "{operation} failed at 0x{address:X}: Windows error {code}, transferred {transferred} bytes"
    )]
    Memory {
        operation: &'static str,
        address: u64,
        code: u32,
        transferred: usize,
    },
    #[error("target process has exited")]
    ProcessExited,
    #[error("operation cancelled")]
    Cancelled,
    #[error("scan is incomplete; {matches} readable candidates matched")]
    IncompleteScan { matches: u64 },
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("script failed: {0}")]
    Script(String),
    #[error("{source}")]
    ScriptOutput {
        source: Box<Error>,
        logs: Vec<String>,
    },
}

pub fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
