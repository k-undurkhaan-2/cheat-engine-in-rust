use crate::{Diagnostic, syntax::AaResult};
use ce_core::{Cancellation, MemoryAccess, read_exact};
use iced_x86::{Decoder, DecoderError, DecoderOptions, Encoder, Instruction};

pub(crate) struct ReadDependency {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub line: usize,
}
impl ReadDependency {
    pub fn verify(&self, memory: &dyn MemoryAccess) -> AaResult<()> {
        let mut current = vec![0; self.bytes.len()];
        read_exact(memory, self.address, &mut current)
            .map_err(|e| Diagnostic::new(self.line, e.to_string()))?;
        if current != self.bytes {
            return Err(Diagnostic::new(
                self.line,
                format!("reassemble source changed at 0x{:X}", self.address),
            ));
        }
        Ok(())
    }
}
pub(crate) struct RelocatedInstruction {
    pub dependency: ReadDependency,
    instruction: Instruction,
    bits: u32,
}
impl RelocatedInstruction {
    pub fn read(
        memory: &dyn MemoryAccess,
        address: u64,
        line: usize,
        cancel: &Cancellation,
    ) -> AaResult<Self> {
        let bits = (memory.pointer_width() * 8) as u32;
        let mut bytes = Vec::new();
        for offset in 0..15 {
            cancel
                .check()
                .map_err(|e| Diagnostic::new(line, e.to_string()))?;
            let at = address
                .checked_add(offset)
                .ok_or_else(|| Diagnostic::new(line, "instruction address overflow"))?;
            let mut byte = [0];
            read_exact(memory, at, &mut byte).map_err(|e| {
                Diagnostic::new(
                    line,
                    format!("cannot read complete instruction at 0x{address:X}: {e}"),
                )
            })?;
            bytes.push(byte[0]);
            let mut decoder = Decoder::with_ip(bits, &bytes, address, DecoderOptions::NONE);
            let mut instruction = decoder.decode();
            if !instruction.is_invalid() {
                instruction.as_near_branch();
                return Ok(Self {
                    dependency: ReadDependency {
                        address,
                        bytes,
                        line,
                    },
                    instruction,
                    bits,
                });
            }
            if decoder.last_error() != DecoderError::NoMoreBytes {
                break;
            }
        }
        Err(Diagnostic::new(
            line,
            format!("invalid or truncated instruction at 0x{address:X}"),
        ))
    }
    pub fn encode(&self, address: u64) -> AaResult<Vec<u8>> {
        let mut encoder = Encoder::new(self.bits);
        encoder.encode(&self.instruction, address).map_err(|e| {
            Diagnostic::new(
                self.dependency.line,
                format!("reassemble at 0x{address:X}: {e}"),
            )
        })?;
        Ok(encoder.take_buffer())
    }
}
