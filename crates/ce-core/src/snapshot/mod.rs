//! Persistent, process-bound datasets. Capture is live; readers never attach.
mod capture;
mod format;
mod reader;
pub(crate) mod sort;
pub use capture::capture_snapshot;
pub use format::*;
pub use reader::{SnapshotDiffStats, SnapshotReader, diff_snapshots};

pub mod hex {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("0x{value:016X}"))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Text(String),
            Number(u64),
        }
        match Input::deserialize(d)? {
            Input::Number(n) => Ok(n),
            Input::Text(s) => u64::from_str_radix(
                s.strip_prefix("0x")
                    .or_else(|| s.strip_prefix("0X"))
                    .unwrap_or(&s),
                16,
            )
            .map_err(serde::de::Error::custom),
        }
    }
}
