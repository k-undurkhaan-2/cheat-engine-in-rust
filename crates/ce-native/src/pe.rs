//! Bounded PE inspection. This module never maps or initializes native code.
use ce_core::{Result, invalid};
use serde::Serialize;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct ExportInfo {
    pub ordinal: u32,
    pub names: Vec<String>,
    pub rva: u32,
    pub forwarder: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct DllInspection {
    pub path: PathBuf,
    pub machine: u16,
    pub architecture: String,
    pub is_dll: bool,
    pub imports: Vec<String>,
    pub exports: Vec<ExportInfo>,
    pub has_cer_entries: bool,
}
struct Pe<'a> {
    bytes: &'a [u8],
    sections: Vec<(u32, u32, u32, u32)>,
    headers: u32,
}
fn range(b: &[u8], off: usize, len: usize) -> Result<&[u8]> {
    b.get(
        off..off
            .checked_add(len)
            .ok_or_else(|| invalid("PE offset overflow"))?,
    )
    .ok_or_else(|| invalid("truncated PE data"))
}
fn u16at(b: &[u8], o: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(range(b, o, 2)?.try_into().unwrap()))
}
fn u32at(b: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(range(b, o, 4)?.try_into().unwrap()))
}
impl Pe<'_> {
    fn at(&self, rva: u32, len: usize) -> Result<&[u8]> {
        let end = u64::from(rva)
            .checked_add(len as u64)
            .ok_or_else(|| invalid("PE RVA overflow"))?;
        if end <= self.headers as u64 {
            return range(self.bytes, rva as usize, len);
        }
        for &(va, vs, raw, rs) in &self.sections {
            if rva >= va && end <= va as u64 + vs.max(rs) as u64 {
                let offset = rva - va;
                if offset as u64 + len as u64 > rs as u64 {
                    return Err(invalid("PE RVA has no file backing"));
                }
                return range(
                    self.bytes,
                    raw.checked_add(offset)
                        .ok_or_else(|| invalid("PE file offset overflow"))?
                        as usize,
                    len,
                );
            }
        }
        Err(invalid("PE RVA outside sections"))
    }
    fn text(&self, rva: u32) -> Result<String> {
        let mut bytes = Vec::new();
        for offset in 0..4096u32 {
            let c = self.at(
                rva.checked_add(offset)
                    .ok_or_else(|| invalid("PE string overflow"))?,
                1,
            )?[0];
            if c == 0 {
                return String::from_utf8(bytes).map_err(|_| invalid("non-UTF8 PE name"));
            }
            bytes.push(c);
        }
        Err(invalid("unterminated PE name"))
    }
}
pub fn inspect_dll(path: &Path) -> Result<DllInspection> {
    let path = path.canonicalize()?;
    let mut bytes = Vec::new();
    File::open(&path)?
        .take(256 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 256 * 1024 * 1024 {
        return Err(invalid("PE inspection limit is 256 MiB"));
    }
    inspect_bytes(path, &bytes)
}
fn inspect_bytes(path: PathBuf, b: &[u8]) -> Result<DllInspection> {
    if range(b, 0, 2)? != b"MZ" {
        return Err(invalid("invalid DOS signature"));
    }
    let p = u32at(b, 60)? as usize;
    if p < 64 || range(b, p, 4)? != b"PE\0\0" {
        return Err(invalid("invalid PE signature"));
    }
    let machine = u16at(b, p + 4)?;
    let count = u16at(b, p + 6)? as usize;
    let os = u16at(b, p + 20)? as usize;
    let is_dll = u16at(b, p + 22)? & 0x2000 != 0;
    let optional = range(b, p + 24, os)?;
    let dir = match u16at(optional, 0)? {
        0x20b => 112,
        0x10b => 96,
        _ => return Err(invalid("unknown PE optional header")),
    };
    let directories = u32at(optional, dir - 4)? as usize;
    if count > 96 {
        return Err(invalid("too many PE sections"));
    }
    let mut pe = Pe {
        bytes: b,
        sections: Vec::new(),
        headers: u32at(optional, 60)?,
    };
    for i in 0..count {
        let s = range(b, p + 24 + os + i * 40, 40)?;
        pe.sections
            .push((u32at(s, 12)?, u32at(s, 8)?, u32at(s, 20)?, u32at(s, 16)?));
    }
    let directory = |index: usize| -> Result<(u32, u32)> {
        if index >= directories {
            return Ok((0, 0));
        }
        Ok((
            u32at(optional, dir + 8 * index)?,
            u32at(optional, dir + 8 * index + 4)?,
        ))
    };
    let mut exports = Vec::new();
    let (er, es) = directory(0)?;
    if er != 0 {
        let end = er
            .checked_add(es)
            .ok_or_else(|| invalid("PE export bounds"))?;
        if es < 40 {
            return Err(invalid("short export directory"));
        }
        let d = pe.at(er, 40)?;
        let base = u32at(d, 16)?;
        let nf = u32at(d, 20)?;
        let nn = u32at(d, 24)?;
        if nf > 100_000 || nn > 100_000 {
            return Err(invalid("PE export count limit"));
        }
        let functions = pe.at(u32at(d, 28)?, nf as usize * 4)?;
        let names = pe.at(u32at(d, 32)?, nn as usize * 4)?;
        let ordinals = pe.at(u32at(d, 36)?, nn as usize * 2)?;
        let mut labels = vec![Vec::new(); nf as usize];
        for i in 0..nn as usize {
            let index = u16at(ordinals, i * 2)? as usize;
            labels
                .get_mut(index)
                .ok_or_else(|| invalid("export name ordinal out of bounds"))?
                .push(pe.text(u32at(names, i * 4)?)?);
        }
        for (i, names) in labels.into_iter().enumerate() {
            let rva = u32at(functions, i * 4)?;
            if rva == 0 {
                continue;
            }
            let forwarder = if (er..end).contains(&rva) {
                Some(pe.text(rva)?)
            } else {
                None
            };
            exports.push(ExportInfo {
                ordinal: base
                    .checked_add(i as u32)
                    .ok_or_else(|| invalid("ordinal overflow"))?,
                names,
                rva,
                forwarder,
            });
        }
    }
    let mut imports = Vec::new();
    let (ir, is) = directory(1)?;
    if ir != 0 {
        let mut terminated = false;
        for i in 0..(is / 20).min(100_000) {
            let rva = ir
                .checked_add(i * 20)
                .ok_or_else(|| invalid("import RVA overflow"))?;
            let d = pe.at(rva, 20)?;
            if d.iter().all(|b| *b == 0) {
                terminated = true;
                break;
            }
            imports.push(pe.text(u32at(d, 12)?)?);
        }
        if !terminated {
            return Err(invalid("unterminated import directory"));
        }
    }
    let has = |name: &str| exports.iter().any(|e| e.names.iter().any(|n| n == name));
    let has_cer_entries = has("ce_script_abi_version") && has("ce_script_main");
    Ok(DllInspection {
        path,
        machine,
        architecture: match machine {
            0x8664 => "x64",
            0x14c => "x86",
            0xaa64 => "arm64",
            _ => "unknown",
        }
        .into(),
        is_dll,
        imports,
        exports,
        has_cer_entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_pe_reports_names_ordinals_forwarders_imports_and_architecture() {
        fn put16(b: &mut [u8], p: usize, v: u16) {
            b[p..p + 2].copy_from_slice(&v.to_le_bytes());
        }
        fn put32(b: &mut [u8], p: usize, v: u32) {
            b[p..p + 4].copy_from_slice(&v.to_le_bytes());
        }
        for (machine, magic, dir, arch) in [(0x8664, 0x20b, 112, "x64"), (0x14c, 0x10b, 96, "x86")]
        {
            let mut b = vec![0u8; 0x800];
            b[..2].copy_from_slice(b"MZ");
            put32(&mut b, 60, 64);
            b[64..68].copy_from_slice(b"PE\0\0");
            put16(&mut b, 68, machine);
            put16(&mut b, 70, 1);
            put16(&mut b, 84, 240);
            put16(&mut b, 86, 0x2000);
            put16(&mut b, 88, magic);
            put32(&mut b, 88 + 60, 0x400);
            put32(&mut b, 88 + dir - 4, 2);
            for (p, v) in [
                (88 + dir, 0x1000),
                (88 + dir + 4, 0x180),
                (88 + dir + 8, 0x1180),
                (88 + dir + 12, 40),
                (328 + 8, 0x400),
                (328 + 12, 0x1000),
                (328 + 16, 0x400),
                (328 + 20, 0x400),
                (0x410, 10),
                (0x414, 3),
                (0x418, 2),
                (0x41c, 0x1040),
                (0x420, 0x1050),
                (0x424, 0x1060),
                (0x440, 0x2000),
                (0x444, 0x2001),
                (0x448, 0x1100),
                (0x450, 0x1080),
                (0x454, 0x10a0),
                (0x58c, 0x11d0),
            ] {
                put32(&mut b, p, v);
            }
            put16(&mut b, 0x462, 1);
            for (p, text) in [
                (0x480, "ce_script_abi_version\0"),
                (0x4a0, "ce_script_main\0"),
                (0x500, "KERNEL32.Sleep\0"),
                (0x5d0, "dependency.dll\0"),
            ] {
                b[p..p + text.len()].copy_from_slice(text.as_bytes());
            }
            let info = inspect_bytes(PathBuf::new(), &b).unwrap();
            assert_eq!(info.architecture, arch);
            assert!(info.has_cer_entries);
            assert_eq!(info.exports[2].ordinal, 12);
            assert_eq!(info.exports[2].forwarder.as_deref(), Some("KERNEL32.Sleep"));
            assert!(info.exports[2].names.is_empty());
            assert_eq!(info.imports, ["dependency.dll"]);
            put16(&mut b, 0x462, 99);
            assert!(inspect_bytes(PathBuf::new(), &b).is_err());
        }
    }
    #[test]
    fn malformed_headers_do_not_panic() {
        for len in 0..512 {
            assert!(inspect_bytes(PathBuf::new(), &vec![0; len]).is_err());
        }
        let mut b = vec![0; 256];
        b[..2].copy_from_slice(b"MZ");
        b[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(inspect_bytes(PathBuf::new(), &b).is_err());
    }
}
