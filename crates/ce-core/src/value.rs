use crate::{Result, invalid};
use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Utf8,
    Utf16,
    Bytes,
}
impl FromStr for ValueType {
    type Err = crate::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "u8" | "byte" => Ok(Self::U8),
            "i8" => Ok(Self::I8),
            "u16" => Ok(Self::U16),
            "i16" => Ok(Self::I16),
            "u32" => Ok(Self::U32),
            "i32" => Ok(Self::I32),
            "u64" => Ok(Self::U64),
            "i64" => Ok(Self::I64),
            "f32" | "float" => Ok(Self::F32),
            "f64" | "double" => Ok(Self::F64),
            "utf8" | "string" => Ok(Self::Utf8),
            "utf16" => Ok(Self::Utf16),
            "bytes" | "aob" => Ok(Self::Bytes),
            _ => Err(invalid(format!("unknown type: {s}"))),
        }
    }
}
impl ValueType {
    pub fn width(self) -> Option<usize> {
        match self {
            Self::U8 | Self::I8 => Some(1),
            Self::U16 | Self::I16 => Some(2),
            Self::U32 | Self::I32 | Self::F32 => Some(4),
            Self::U64 | Self::I64 | Self::F64 => Some(8),
            _ => None,
        }
    }
    pub fn encode(self, text: &str) -> Result<Vec<u8>> {
        macro_rules! integer {
            ($t:ty) => {{
                let value = if let Some(hex) = text.strip_prefix("0x") {
                    <$t>::from_str_radix(hex, 16)
                } else {
                    text.parse::<$t>()
                }
                .map_err(|e| invalid(e.to_string()))?;
                Ok(value.to_le_bytes().to_vec())
            }};
        }
        match self {
            Self::U8 => integer!(u8),
            Self::I8 => integer!(i8),
            Self::U16 => integer!(u16),
            Self::I16 => integer!(i16),
            Self::U32 => integer!(u32),
            Self::I32 => integer!(i32),
            Self::U64 => integer!(u64),
            Self::I64 => integer!(i64),
            Self::F32 => Ok(text
                .parse::<f32>()
                .map_err(|e| invalid(e.to_string()))?
                .to_le_bytes()
                .to_vec()),
            Self::F64 => Ok(text
                .parse::<f64>()
                .map_err(|e| invalid(e.to_string()))?
                .to_le_bytes()
                .to_vec()),
            Self::Utf8 => Ok(text.as_bytes().to_vec()),
            Self::Utf16 => Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Self::Bytes => {
                let pattern = BytePattern::parse(text)?;
                if pattern.masks.iter().any(|m| *m != 255) {
                    return Err(invalid("wildcards cannot be written as bytes"));
                }
                Ok(pattern.bytes)
            }
        }
    }
    pub fn format(self, bytes: &[u8]) -> String {
        macro_rules! number {
            ($t:ty) => {
                <$t>::from_le_bytes(bytes.try_into().expect("validated value width")).to_string()
            };
        }
        if let Some(width) = self.width()
            && bytes.len() != width
        {
            return "<invalid width>".into();
        }
        match self {
            Self::U8 => number!(u8),
            Self::I8 => number!(i8),
            Self::U16 => number!(u16),
            Self::I16 => number!(i16),
            Self::U32 => number!(u32),
            Self::I32 => number!(i32),
            Self::U64 => number!(u64),
            Self::I64 => number!(i64),
            Self::F32 => number!(f32),
            Self::F64 => number!(f64),
            Self::Utf8 => String::from_utf8_lossy(bytes).trim_end_matches('\0').into(),
            Self::Utf16 => String::from_utf16_lossy(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect::<Vec<_>>(),
            )
            .trim_end_matches('\0')
            .into(),
            Self::Bytes => {
                const HEX: &[u8] = b"0123456789ABCDEF";
                let mut text = String::with_capacity(bytes.len().saturating_mul(3));
                for &byte in bytes {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push(HEX[(byte >> 4) as usize] as char);
                    text.push(HEX[(byte & 15) as usize] as char);
                }
                text
            }
        }
    }
    pub fn compare(self, left: &[u8], right: &[u8], epsilon: f64) -> Option<Ordering> {
        macro_rules! compare {
            ($t:ty) => {{
                let a = <$t>::from_le_bytes(left.try_into().ok()?);
                let b = <$t>::from_le_bytes(right.try_into().ok()?);
                a.partial_cmp(&b)
            }};
        }
        match self {
            Self::U8 => compare!(u8),
            Self::I8 => compare!(i8),
            Self::U16 => compare!(u16),
            Self::I16 => compare!(i16),
            Self::U32 => compare!(u32),
            Self::I32 => compare!(i32),
            Self::U64 => compare!(u64),
            Self::I64 => compare!(i64),
            Self::F32 | Self::F64 => {
                let convert = |v: &[u8]| -> Option<f64> {
                    if self == Self::F32 {
                        Some(f32::from_le_bytes(v.try_into().ok()?) as f64)
                    } else {
                        Some(f64::from_le_bytes(v.try_into().ok()?))
                    }
                };
                let a = convert(left)?;
                let b = convert(right)?;
                if a == b || (a - b).abs() <= epsilon {
                    Some(Ordering::Equal)
                } else {
                    a.partial_cmp(&b)
                }
            }
            _ => Some(left.cmp(right)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BytePattern {
    pub bytes: Vec<u8>,
    pub masks: Vec<u8>,
}
impl BytePattern {
    pub fn parse(text: &str) -> Result<Self> {
        let mut bytes = Vec::new();
        let mut masks = Vec::new();
        for part in text.split_whitespace() {
            let part = if part == "?" || part == "*" {
                "??"
            } else {
                part
            };
            if part.len() != 2 || !part.is_ascii() {
                return Err(invalid(
                    "byte patterns require two hex digits or wildcards per byte",
                ));
            }
            let mut byte = 0;
            let mut mask = 0;
            for c in part.chars() {
                byte <<= 4;
                mask <<= 4;
                if c != '?' && c != '*' {
                    byte |= c.to_digit(16).ok_or_else(|| invalid("invalid hex digit"))? as u8;
                    mask |= 15;
                }
            }
            bytes.push(byte);
            masks.push(mask);
        }
        if bytes.is_empty() {
            return Err(invalid("empty byte pattern"));
        }
        Ok(Self { bytes, masks })
    }
    pub fn matches(&self, data: &[u8]) -> bool {
        data.len() == self.bytes.len()
            && data
                .iter()
                .zip(&self.bytes)
                .zip(&self.masks)
                .all(|((a, b), m)| a & m == b & m)
    }
}
