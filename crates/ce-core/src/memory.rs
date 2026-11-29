use crate::{Error, Result, invalid};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub name: String,
    pub base: u64,
    pub size: u64,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RegionKind {
    Private,
    Image,
    Mapped,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRegion {
    pub base: u64,
    pub size: u64,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    pub kind: RegionKind,
}

pub trait MemoryAccess: Send + Sync {
    fn duplicate_into(&self, _pid: u32) -> Result<u64> {
        Err(Error::Unsupported("process handle duplication".into()))
    }
    fn pid(&self) -> u32;
    fn pointer_width(&self) -> usize;
    fn is_alive(&self) -> bool;
    fn regions(&self) -> Result<Vec<MemoryRegion>>;
    fn modules(&self) -> Result<Vec<ModuleInfo>>;
    fn read_into(&self, address: u64, buffer: &mut [u8]) -> Result<usize>;
    fn write(&self, address: u64, data: &[u8]) -> Result<usize>;
}

pub fn read_exact(memory: &dyn MemoryAccess, address: u64, buffer: &mut [u8]) -> Result<()> {
    checked_range(memory, address, buffer.len())?;
    let transferred = memory.read_into(address, buffer)?;
    if transferred != buffer.len() {
        return Err(Error::Memory {
            operation: "read",
            address,
            code: 299,
            transferred,
        });
    }
    Ok(())
}

pub fn checked_range(memory: &dyn MemoryAccess, address: u64, length: usize) -> Result<()> {
    let end = address
        .checked_add(length as u64)
        .ok_or_else(|| invalid("address overflow"))?;
    if memory.pointer_width() == 4 && end > (1_u64 << 32) {
        return Err(invalid("address exceeds x86 address space"));
    }
    Ok(())
}

pub fn write_exact(
    memory: &dyn MemoryAccess,
    address: u64,
    data: &[u8],
    verify: bool,
) -> Result<usize> {
    checked_range(memory, address, data.len())?;
    let transferred = memory.write(address, data)?;
    if transferred != data.len() {
        return Err(Error::Memory {
            operation: "write",
            address,
            code: 299,
            transferred,
        });
    }
    if verify {
        let mut actual = vec![0; data.len()];
        read_exact(memory, address, &mut actual)?;
        if actual != data {
            return Err(invalid("write verification failed: target value changed"));
        }
    }
    Ok(transferred)
}

pub fn read_pointer(memory: &dyn MemoryAccess, address: u64) -> Result<u64> {
    let mut data = [0; 8];
    read_exact(memory, address, &mut data[..memory.pointer_width()])?;
    Ok(u64::from_le_bytes(data))
}

pub fn read_many(
    memory: &dyn MemoryAccess,
    requests: &mut [(u64, &mut [u8])],
) -> Vec<Result<usize>> {
    requests
        .iter_mut()
        .map(|(address, buffer)| {
            checked_range(memory, *address, buffer.len())?;
            memory.read_into(*address, buffer)
        })
        .collect()
}
pub fn write_many(
    memory: &dyn MemoryAccess,
    requests: &[(u64, &[u8])],
    verify: bool,
) -> Vec<Result<usize>> {
    requests
        .iter()
        .map(|(address, bytes)| write_exact(memory, *address, bytes, verify))
        .collect()
}
