use ce_core::{Result, invalid};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

pub const CALL_SPEC_VERSION: u32 = 1;
pub const MAX_CALL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CALL_ARGS: usize = 64;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReturnType {
    Void,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BufferDirection {
    In,
    Out,
    Inout,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum CallArg {
    I8 {
        value: String,
    },
    U8 {
        value: String,
    },
    I16 {
        value: String,
    },
    U16 {
        value: String,
    },
    I32 {
        value: String,
    },
    U32 {
        value: String,
    },
    I64 {
        value: String,
    },
    U64 {
        value: String,
    },
    F32 {
        value: String,
    },
    F64 {
        value: String,
    },
    Utf8 {
        value: String,
    },
    Utf16 {
        value: String,
    },
    Buffer {
        direction: BufferDirection,
        size: usize,
        hex: Option<String>,
    },
    Null {},
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallSpec {
    pub version: u32,
    pub return_type: ReturnType,
    pub args: Vec<CallArg>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallValue {
    #[serde(rename = "type")]
    pub ty: ReturnType,
    /// Decimal numeric text (including NaN/inf/-inf); absent for void.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutputBuffer {
    pub index: usize,
    pub hex: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallResult {
    pub return_value: CallValue,
    pub buffers: Vec<OutputBuffer>,
}

impl CallSpec {
    pub fn load(path: &Path) -> Result<Self> {
        // Bound the read as well as the metadata check, including files that grow.
        let mut bytes = Vec::new();
        File::open(path)?
            .take((MAX_CALL_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_CALL_BYTES {
            return Err(invalid("call spec exceeds 16 MiB"));
        }
        let spec: Self = serde_json::from_slice(&bytes)
            .map_err(|e| invalid(format!("call spec {}: {e}", path.display())))?;
        spec.validate()?;
        Ok(spec)
    }
    pub fn validate(&self) -> Result<()> {
        self.prepare().map(|_| ())
    }
    fn prepare(&self) -> Result<Vec<OwnedArg>> {
        if self.version != CALL_SPEC_VERSION {
            return Err(invalid(format!(
                "unsupported call spec version {}",
                self.version
            )));
        }
        if self.args.len() > MAX_CALL_ARGS {
            return Err(invalid("call spec exceeds 64 arguments"));
        }
        let mut total = 0usize;
        for (index, arg) in self.args.iter().enumerate() {
            let length = arg
                .byte_length()
                .map_err(|e| invalid(format!("argument {index}: {e}")))?;
            total = total
                .checked_add(length)
                .filter(|n| *n <= MAX_CALL_BYTES)
                .ok_or_else(|| invalid("argument buffers exceed 16 MiB"))?;
        }
        self.args
            .iter()
            .enumerate()
            .map(|(index, arg)| {
                arg.prepare()
                    .map_err(|e| invalid(format!("argument {index}: {e}")))
            })
            .collect()
    }
}

// Fixed numeric storage and owned backing allocations never move during ffi_call.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
enum OwnedArg {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Bytes(Vec<u8>),
    Wide(Vec<u16>),
    Null,
}

fn integer(text: &str) -> Result<i128> {
    let (negative, digits) = if let Some(rest) = text.strip_prefix('-') {
        (true, rest)
    } else {
        (false, text.strip_prefix('+').unwrap_or(text))
    };
    let (radix, digits) = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, digits),
    };
    if digits.is_empty()
        || !digits.bytes().all(|b| {
            if radix == 16 {
                b.is_ascii_hexdigit()
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Err(invalid("expected a decimal or 0x-prefixed integer string"));
    }
    let value = i128::from_str_radix(digits, radix).map_err(|_| invalid("integer out of range"))?;
    Ok(if negative { -value } else { value })
}

impl CallArg {
    fn byte_length(&self) -> Result<usize> {
        Ok(match self {
            Self::I8 { .. } | Self::U8 { .. } => 1,
            Self::I16 { .. } | Self::U16 { .. } => 2,
            Self::I32 { .. } | Self::U32 { .. } | Self::F32 { .. } => 4,
            Self::I64 { .. } | Self::U64 { .. } | Self::F64 { .. } | Self::Null {} => 8,
            Self::Utf8 { value } | Self::Utf16 { value } => {
                if value.contains('\0') {
                    return Err(invalid("string contains NUL"));
                }
                if matches!(self, Self::Utf16 { .. }) {
                    (value.encode_utf16().count() + 1) * 2
                } else {
                    value.len() + 1
                }
            }
            Self::Buffer {
                direction,
                size,
                hex,
            } => {
                if *size > MAX_CALL_BYTES {
                    return Err(invalid("buffer exceeds 16 MiB"));
                }
                match (direction, hex) {
                    (BufferDirection::Out, None) => (),
                    (BufferDirection::In | BufferDirection::Inout, Some(hex))
                        if hex.len() == size * 2 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {}
                    _ => {
                        return Err(invalid(
                            "in/inout requires exactly size bytes of hex; out must omit hex",
                        ));
                    }
                }
                // Empty buffers still own a valid, non-null byte allocation.
                (*size).max(1)
            }
        })
    }
    fn prepare(&self) -> Result<OwnedArg> {
        macro_rules! int {
            ($value:expr, $variant:ident, $ty:ty) => {
                OwnedArg::$variant(
                    <$ty>::try_from(integer($value)?)
                        .map_err(|_| invalid(concat!(stringify!($ty), " out of range")))?,
                )
            };
        }
        Ok(match self {
            Self::I8 { value } => int!(value, I8, i8),
            Self::U8 { value } => int!(value, U8, u8),
            Self::I16 { value } => int!(value, I16, i16),
            Self::U16 { value } => int!(value, U16, u16),
            Self::I32 { value } => int!(value, I32, i32),
            Self::U32 { value } => int!(value, U32, u32),
            Self::I64 { value } => int!(value, I64, i64),
            Self::U64 { value } => int!(value, U64, u64),
            Self::F32 { value } => OwnedArg::F32(parse_f32(value)?),
            Self::F64 { value } => OwnedArg::F64(parse_f64(value)?),
            Self::Utf8 { value } => OwnedArg::Bytes(value.bytes().chain([0]).collect()),
            Self::Utf16 { value } => OwnedArg::Wide(value.encode_utf16().chain([0]).collect()),
            Self::Null {} => OwnedArg::Null,
            Self::Buffer { size, hex, .. } => {
                let mut data = vec![0; (*size).max(1)];
                if let Some(hex) = hex {
                    for (byte, pair) in data.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
                        // byte_length validated ASCII hex before any allocation.
                        *byte = (pair[0] as char).to_digit(16).unwrap() as u8 * 16
                            + (pair[1] as char).to_digit(16).unwrap() as u8;
                    }
                }
                OwnedArg::Bytes(data)
            }
        })
    }
}

macro_rules! float_parser {
    ($name:ident, $ty:ty) => {
        fn $name(text: &str) -> Result<$ty> {
            let value = text
                .parse::<$ty>()
                .map_err(|_| invalid(concat!("invalid ", stringify!($ty))))?;
            // Permit explicit special values but reject overflow disguised as infinity.
            if value.is_infinite()
                && !matches!(
                    text.to_ascii_lowercase().as_str(),
                    "inf" | "+inf" | "-inf" | "infinity" | "+infinity" | "-infinity"
                )
            {
                return Err(invalid(concat!(stringify!($ty), " out of range")));
            }
            Ok(value)
        }
    };
}
float_parser!(parse_f32, f32);
float_parser!(parse_f64, f64);

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "exports_win64.rs"]
mod win64;

pub(crate) fn call_export(
    library: &libloading::Library,
    entry: &str,
    spec: &CallSpec,
) -> Result<CallResult> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        win64::call(library, entry, spec)
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (library, entry, spec);
        Err(invalid("C export calls require Windows x64"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn valid(arg: Value) -> bool {
        serde_json::from_value::<CallSpec>(json!({"version":1,"return_type":"void","args":[arg]}))
            .is_ok_and(|s| s.validate().is_ok())
    }
    #[test]
    fn integer_boundaries_and_decimal_semantics() {
        for (ty, min, max) in [
            ("i8", "-128", "127"),
            ("u8", "0", "255"),
            ("i16", "-32768", "32767"),
            ("u16", "0", "65535"),
            ("i32", "-2147483648", "2147483647"),
            ("u32", "0", "4294967295"),
            ("i64", "-9223372036854775808", "9223372036854775807"),
            ("u64", "0", "18446744073709551615"),
        ] {
            assert!(valid(json!({"type":ty,"value":min})));
            assert!(valid(json!({"type":ty,"value":max})));
            assert!(!valid(
                json!({"type":ty,"value":(min.parse::<i128>().unwrap()-1).to_string()})
            ));
            assert!(!valid(
                json!({"type":ty,"value":(max.parse::<i128>().unwrap()+1).to_string()})
            ));
        }
        assert_eq!(integer("35").unwrap(), 35);
        assert_eq!(integer("0x35").unwrap(), 53);
        assert_eq!(integer("-0x80").unwrap(), -128);
        for s in ["FF", "", " 7", "0x", "1.0", "--1", "0x+7"] {
            assert!(integer(s).is_err());
        }
        assert!(valid(json!({"type":"u64","value":"0xffffffffffffffff"})));
    }
    #[test]
    fn floats_strings_buffers_and_strict_schema() {
        for ty in ["f32", "f64"] {
            for value in ["NaN", "inf", "-inf", "-0.0", "1.25"] {
                assert!(valid(json!({"type":ty,"value":value})));
            }
            assert!(!valid(json!({"type":ty,"value":"1e999"})));
        }
        for ty in ["utf8", "utf16"] {
            assert!(valid(json!({"type":ty,"value":"中文🦀"})));
            assert!(!valid(json!({"type":ty,"value":"a\0b"})));
        }
        assert!(valid(json!({"type":"null"})));
        assert!(!valid(json!({"type":"pointer","value":"0x1000"})));
        assert!(!valid(json!({"type":"null","value":0})));
        assert!(!valid(json!({"type":"i32","value":7})));
        assert!(valid(
            json!({"type":"buffer","direction":"inout","size":2,"hex":"ff00"})
        ));
        for arg in [
            json!({"type":"buffer","direction":"in","size":2,"hex":"ff"}),
            json!({"type":"buffer","direction":"out","size":1,"hex":"00"}),
            json!({"type":"buffer","direction":"inout","size":1}),
            json!({"type":"buffer","direction":"in","size":1,"hex":"zz"}),
            json!({"type":"buffer","direction":"out","size":MAX_CALL_BYTES+1}),
        ] {
            assert!(!valid(arg));
        }
    }
    #[test]
    fn version_count_file_and_aggregate_limits() {
        let mut spec = CallSpec {
            version: 1,
            return_type: ReturnType::Void,
            args: vec![CallArg::Null {}; 64],
        };
        assert!(spec.validate().is_ok());
        spec.args.push(CallArg::Null {});
        assert!(spec.validate().is_err());
        spec.args = vec![
            CallArg::Buffer {
                direction: BufferDirection::Out,
                size: MAX_CALL_BYTES,
                hex: None,
            },
            CallArg::Null {},
        ];
        assert!(spec.validate().is_err());
        spec.args.clear();
        spec.version = 2;
        assert!(spec.validate().is_err());
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len((MAX_CALL_BYTES + 1) as u64).unwrap();
        assert!(
            CallSpec::load(file.path())
                .unwrap_err()
                .to_string()
                .contains("16 MiB")
        );
        let mut wrong = serde_json::to_value(&spec).unwrap();
        wrong["return_type"] = json!("utf8");
        assert!(serde_json::from_value::<CallSpec>(wrong).is_err());
    }
}
