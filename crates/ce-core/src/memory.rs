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
    #[serde(default)]
    pub copy_on_write: Option<bool>,
    pub kind: RegionKind,
}

/// Opaque operating-system page protection, retained verbatim for restoration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PageProtection(pub u32);
impl PageProtection {
    pub const READ_WRITE: Self = Self(0x04);
    pub const EXECUTE_READ_WRITE: Self = Self(0x40);
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ProtectionRegion {
    pub base: u64,
    pub size: u64,
    pub protection: PageProtection,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub created: u64,
}
impl ProcessIdentity {
    pub fn of(memory: &dyn MemoryAccess) -> Result<Self> {
        Ok(Self {
            pid: memory.pid(),
            created: memory.creation_time()?,
        })
    }
}

pub trait MemoryAccess: Send + Sync {
    /// Allocate target memory, optionally entirely within signed-rel32 reach of `near`.
    fn allocate(
        &self,
        _size: usize,
        _near: Option<u64>,
        _protection: PageProtection,
    ) -> Result<u64> {
        Err(Error::Unsupported("target memory allocation".into()))
    }
    fn release(&self, _base: u64) -> Result<()> {
        Err(Error::Unsupported("target memory release".into()))
    }
    fn protection(&self, _address: u64) -> Result<ProtectionRegion> {
        Err(Error::Unsupported("target page protection query".into()))
    }
    fn protect(&self, _address: u64, _size: usize, _protection: PageProtection) -> Result<()> {
        Err(Error::Unsupported("target page protection change".into()))
    }
    fn flush_instructions(&self, _address: u64, _size: usize) -> Result<()> {
        Err(Error::Unsupported("instruction cache flush".into()))
    }
    /// Stable creation identity for persistent captures. Test backends may override it.
    fn creation_time(&self) -> Result<u64> {
        Err(Error::Unsupported("process creation identity".into()))
    }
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

pub fn unix_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

/// Read a bounded range, falling back to page reads and marking every valid byte.
pub fn read_valid(
    memory: &dyn MemoryAccess,
    address: u64,
    data: &mut [u8],
    valid: &mut [u8],
    cancel: &crate::Cancellation,
) -> Result<u64> {
    checked_range(memory, address, data.len())?;
    if valid.len() != data.len() {
        return Err(invalid("validity length mismatch"));
    }
    cancel.check()?;
    if !memory.is_alive() {
        return Err(Error::ProcessExited);
    }
    data.fill(0);
    valid.fill(0);
    match memory.read_into(address, data) {
        Ok(n) if n == data.len() => {
            valid.fill(1);
            return Ok(n as u64);
        }
        Err(Error::ProcessExited) => return Err(Error::ProcessExited),
        _ => {}
    }
    let mut offset = 0;
    let mut total = 0;
    while offset < data.len() {
        cancel.check()?;
        let addr = address + offset as u64;
        let size = (4096 - (addr % 4096) as usize).min(data.len() - offset);
        let n = match memory.read_into(addr, &mut data[offset..offset + size]) {
            Ok(n) => n,
            Err(Error::Memory { transferred, .. }) => transferred,
            Err(e) => return Err(e),
        }
        .min(size);
        valid[offset..offset + n].fill(1);
        data[offset + n..offset + size].fill(0);
        total += n as u64;
        offset += size;
    }
    Ok(total)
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
