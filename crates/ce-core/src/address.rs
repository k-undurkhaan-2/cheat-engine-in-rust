use crate::{MemoryAccess, Result, invalid, read_pointer};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

pub type Symbols = Arc<RwLock<BTreeMap<String, u64>>>;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddressExpr {
    pub base: String,
    pub offsets: Vec<i64>,
}
impl AddressExpr {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            offsets: Vec::new(),
        }
    }
    pub fn resolve(&self, memory: &dyn MemoryAccess, symbols: &Symbols) -> Result<u64> {
        let mut value = resolve_expression(&self.base, memory, symbols)?;
        // CT stores the final offset first, while dereferencing proceeds from the base.
        for offset in self.offsets.iter().rev() {
            value = read_pointer(memory, value)?
                .checked_add_signed(*offset)
                .ok_or_else(|| invalid("pointer offset overflow"))?;
        }
        if memory.pointer_width() == 4 && value > u32::MAX as u64 {
            return Err(invalid("pointer exceeds x86 address space"));
        }
        Ok(value)
    }
}
pub fn resolve_expression(text: &str, memory: &dyn MemoryAccess, symbols: &Symbols) -> Result<u64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid("empty address"));
    }
    let mut quoted = false;
    let mut depth = 0_i32;
    let mut split = None;
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth -= 1,
            '+' | '-' if !quoted && depth == 0 && i > 0 => split = Some((i, c)),
            _ => {}
        }
        if depth < 0 {
            return Err(invalid("unbalanced address brackets"));
        }
    }
    if quoted || depth != 0 {
        return Err(invalid("unbalanced address expression"));
    }
    if let Some((i, op)) = split {
        let left = resolve_expression(&text[..i], memory, symbols)?;
        let right = resolve_expression(&text[i + 1..], memory, symbols)?;
        return if op == '+' {
            left.checked_add(right)
        } else {
            left.checked_sub(right)
        }
        .ok_or_else(|| invalid("address arithmetic overflow"));
    }
    if text.starts_with('[') && text.ends_with(']') {
        return read_pointer(
            memory,
            resolve_expression(&text[1..text.len() - 1], memory, symbols)?,
        );
    }
    let key = text.trim_matches('"').to_ascii_lowercase();
    if let Some(value) = symbols
        .read()
        .map_err(|_| invalid("symbol lock poisoned"))?
        .get(&key)
    {
        return Ok(*value);
    }
    if let Some(decimal) = key.strip_prefix('#') {
        return decimal
            .parse()
            .map_err(|_| invalid("invalid decimal address"));
    }
    if let Ok(number) = u64::from_str_radix(key.strip_prefix("0x").unwrap_or(&key), 16) {
        return Ok(number);
    }
    memory
        .modules()?
        .into_iter()
        .find(|m| m.name.eq_ignore_ascii_case(&key))
        .map(|m| m.base)
        .ok_or_else(|| invalid(format!("unknown symbol: {text}")))
}
