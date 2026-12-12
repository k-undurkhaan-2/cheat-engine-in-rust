use std::{collections::BTreeMap, sync::Arc};

/// Binary data stays out of assembly text. Keys are one-based expanded line numbers.
pub type BinaryAssets = BTreeMap<usize, Arc<[u8]>>;

#[derive(Clone, Debug, Default)]
pub struct PreparedScript {
    pub text: String,
    pub binaries: BinaryAssets,
    pub locations: Vec<crate::SourceLocation>,
}
impl PreparedScript {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            binaries: BinaryAssets::new(),
            locations: Vec::new(),
        }
    }
}
