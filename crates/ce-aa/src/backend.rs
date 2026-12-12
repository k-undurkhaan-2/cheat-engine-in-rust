use crate::Diagnostic;
use std::{collections::BTreeMap, ffi::CStr};

#[repr(C)]
struct Symbol {
    name: *const u8,
    length: usize,
    address: u64,
    error: *const u8,
    error_length: usize,
}
#[repr(C)]
struct Assembly {
    bytes: *mut u8,
    capacity: usize,
    length: usize,
    error_offset: usize,
    error: [std::ffi::c_char; 256],
    positions: *mut SourcePosition,
    position_capacity: usize,
    position_count: usize,
}
#[repr(C)]
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SourcePosition {
    pub input_offset: usize,
    pub output_offset: usize,
    pub length: usize,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct AssemblyOutput {
    pub bytes: Vec<u8>,
    pub positions: Vec<SourcePosition>,
}
unsafe extern "C" {
    fn cer_assemble(
        bits: u32,
        base: u64,
        text: *const u8,
        length: usize,
        symbols: *const Symbol,
        count: usize,
        output: *mut Assembly,
    ) -> i32;
}
/// Assemble without allocating executable memory or executing generated code.
pub fn assemble(
    bits: u32,
    base: u64,
    text: &str,
    symbols: &BTreeMap<String, u64>,
) -> Result<Vec<u8>, Diagnostic> {
    assemble_with_map(bits, base, text, symbols).map(|result| result.bytes)
}
pub fn assemble_with_map(
    bits: u32,
    base: u64,
    text: &str,
    symbols: &BTreeMap<String, u64>,
) -> Result<AssemblyOutput, Diagnostic> {
    assemble_with_symbol_errors(bits, base, text, symbols, &BTreeMap::new())
}

/// Reject unavailable names only when AsmTK resolves an actual symbol operand.
pub(crate) fn assemble_with_symbol_errors(
    bits: u32,
    base: u64,
    text: &str,
    symbols: &BTreeMap<String, u64>,
    symbol_errors: &BTreeMap<String, String>,
) -> Result<AssemblyOutput, Diagnostic> {
    if !matches!(bits, 32 | 64) || text.len() > 1024 * 1024 || text.contains('\0') {
        return Err(Diagnostic::new(1, "invalid architecture or assembly input"));
    }
    let native_symbols: Vec<_> = symbols
        .iter()
        .map(|(name, address)| Symbol {
            name: name.as_ptr(),
            length: name.len(),
            address: *address,
            error: std::ptr::null(),
            error_length: 0,
        })
        .chain(
            symbol_errors
                .iter()
                .filter(|(name, _)| !symbols.contains_key(*name))
                .map(|(name, error)| Symbol {
                    name: name.as_ptr(),
                    length: name.len(),
                    address: 0,
                    error: error.as_ptr(),
                    error_length: error.len(),
                }),
        )
        .collect();
    let mut bytes = vec![0; 1024 * 1024];
    let mut positions = vec![SourcePosition::default(); text.len() + 1];
    let mut out = Assembly {
        bytes: bytes.as_mut_ptr(),
        capacity: bytes.len(),
        length: 0,
        error_offset: 0,
        error: [0; 256],
        positions: positions.as_mut_ptr(),
        position_capacity: positions.len(),
        position_count: 0,
    };
    // All input slices and output storage live through this synchronous, non-retaining call.
    let status = unsafe {
        cer_assemble(
            bits,
            base,
            text.as_ptr(),
            text.len(),
            native_symbols.as_ptr(),
            native_symbols.len(),
            &mut out,
        )
    };
    if status != 0 {
        let offset = out.error_offset.min(text.len());
        let prefix = &text.as_bytes()[..offset];
        let line = prefix.iter().filter(|&&b| b == b'\n').count() + 1;
        let column = prefix
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(offset + 1, |i| offset - i);
        return Err(Diagnostic {
            line,
            column,
            message: unsafe { CStr::from_ptr(out.error.as_ptr()) }
                .to_string_lossy()
                .into_owned(),
            origin: None,
            include_trace: Vec::new(),
        });
    }
    bytes.truncate(out.length);
    positions.truncate(out.position_count);
    Ok(AssemblyOutput { bytes, positions })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encodes_without_execution() {
        for bits in [32, 64] {
            assert_eq!(
                assemble(bits, 0x1000, "push eax\n", &BTreeMap::new()).is_ok(),
                bits == 32
            );
            assert_eq!(
                assemble(bits, 0x1000, "mov eax, 0x1234\nret", &BTreeMap::new()).unwrap(),
                [0xb8, 0x34, 0x12, 0, 0, 0xc3]
            );
            assert!(
                !assemble(
                    bits,
                    0x1000,
                    "fld dword ptr [eax]\nfadd st0, st1\nmovsd xmm0, [eax]\naddsd xmm0, xmm1",
                    &BTreeMap::new()
                )
                .unwrap()
                .is_empty()
            );
        }
    }
    #[test]
    fn branches_and_symbols() {
        let symbols = BTreeMap::from([("destination".into(), 0x2000)]);
        let bytes = assemble(64, 0x1000, "long jmp destination", &symbols).unwrap();
        assert_eq!(bytes, [0xe9, 0xfb, 0x0f, 0, 0]);
        assert!(assemble(64, 0x1000, "jmp 0x10000000000", &symbols).is_err());
        assert!(assemble(64, 0x1000, "jmp missing", &symbols).is_err());
    }
    #[test]
    fn native_source_map_and_diagnostic_offsets() {
        let encoded =
            assemble_with_map(64, 0x1000, "nop\nmov eax,1\nret", &BTreeMap::new()).unwrap();
        let emitting: Vec<_> = encoded
            .positions
            .iter()
            .filter(|p| p.length > 0)
            .map(|p| (p.input_offset, p.output_offset, p.length))
            .collect();
        assert_eq!(emitting, [(0, 0, 1), (4, 1, 5), (14, 6, 1)]);
        assert_eq!(
            assemble(64, 0x1000, "nop\ninvalid_opcode", &BTreeMap::new())
                .unwrap_err()
                .line,
            2
        );
    }
}
