use crate::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, VecDeque},
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDigest {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}
pub fn digest(root: &Path, name: &str, cancel: &Cancellation) -> Result<FileDigest> {
    let mut file = File::open(member(root, name)?)?;
    let bytes = file.metadata()?.len();
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        cancel.check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(FileDigest {
        name: name.into(),
        bytes,
        sha256: format!("{:x}", hash.finalize()),
    })
}
pub fn member(root: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(invalid("invalid pointer dataset member"));
    }
    let path = root.join(name);
    if path.symlink_metadata()?.file_type().is_symlink() {
        return Err(invalid("symbolic pointer dataset member"));
    }
    Ok(path)
}
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)?;
    if file.metadata()?.len() > 16 * 1024 * 1024 {
        return Err(invalid("pointer metadata exceeds 16 MiB"));
    }
    serde_json::from_reader(file).map_err(|e| invalid(e.to_string()))
}
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| invalid(e.to_string()))?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(invalid("pointer metadata exceeds 16 MiB"));
    }
    let mut f = File::create(path)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    Ok(())
}
pub fn stage(output: &Path) -> Result<tempfile::TempDir> {
    if output.as_os_str().is_empty() || output.exists() {
        return Err(invalid("pointer output must be a new dataset path"));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    Ok(tempfile::Builder::new()
        .prefix(".cer-pointer-pending-")
        .tempdir_in(parent)?)
}
pub fn publish(stage: tempfile::TempDir, output: &Path, cancel: &Cancellation) -> Result<()> {
    cancel.check()?;
    if output.exists() {
        return Err(invalid("pointer output already exists"));
    }
    for entry in std::fs::read_dir(stage.path())? {
        let p = entry?.path();
        if p.is_file() {
            std::fs::OpenOptions::new()
                .write(true)
                .open(p)?
                .sync_all()?;
        }
    }
    std::fs::rename(stage.path(), output)?;
    Ok(())
}
pub fn verify(
    root: &Path,
    files: &[FileDigest],
    required: &[&str],
    cancel: &Cancellation,
) -> Result<()> {
    if files.len() != required.len() {
        return Err(invalid("invalid pointer file manifest"));
    }
    for name in required {
        let expected = files
            .iter()
            .find(|f| f.name == *name)
            .ok_or_else(|| invalid("missing pointer index manifest"))?;
        let actual = digest(root, name, cancel)?;
        if actual.bytes != expected.bytes || actual.sha256 != expected.sha256 {
            return Err(invalid(format!("pointer checksum mismatch: {name}")));
        }
    }
    Ok(())
}
pub fn read_pair(reader: &mut impl Read) -> Result<Option<(u64, u64)>> {
    let mut b = [0; 16];
    if reader.read(&mut b[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut b[1..])?;
    Ok(Some((
        u64::from_le_bytes(b[..8].try_into().unwrap()),
        u64::from_le_bytes(b[8..].try_into().unwrap()),
    )))
}
pub fn write_pair(writer: &mut impl Write, row: (u64, u64)) -> Result<()> {
    writer.write_all(&row.0.to_le_bytes())?;
    writer.write_all(&row.1.to_le_bytes())?;
    Ok(())
}
pub fn sort_pairs(
    input: &Path,
    output: &Path,
    budget: usize,
    cancel: &Cancellation,
) -> Result<u64> {
    let temporary = tempfile::tempdir_in(output.parent().unwrap())?;
    let mut reader = BufReader::new(File::open(input)?);
    let capacity = (budget / 32).max(1);
    let mut runs = Vec::new();
    let mut bytes = 0;
    loop {
        cancel.check()?;
        let mut rows = Vec::with_capacity(capacity.min(65536));
        while rows.len() < capacity {
            if let Some(row) = read_pair(&mut reader)? {
                rows.push(row);
            } else {
                break;
            }
        }
        if rows.is_empty() {
            break;
        }
        rows.sort_unstable();
        let path = temporary.path().join(format!("run-{}", runs.len()));
        let mut w = BufWriter::new(File::create(&path)?);
        bytes += rows.len() as u64 * 16;
        for row in rows {
            write_pair(&mut w, row)?;
        }
        w.flush()?;
        runs.push(path);
    }
    let mut pass = 0;
    while runs.len() > 1 {
        let mut next = Vec::new();
        for group in runs.chunks(32) {
            let path = temporary
                .path()
                .join(format!("merge-{pass}-{}", next.len()));
            let mut readers = group
                .iter()
                .map(|p| File::open(p).map(BufReader::new))
                .collect::<std::io::Result<Vec<_>>>()?;
            let mut heap = BinaryHeap::new();
            for (i, r) in readers.iter_mut().enumerate() {
                if let Some(row) = read_pair(r)? {
                    heap.push(Reverse((row, i)));
                }
            }
            let mut out = BufWriter::new(File::create(&path)?);
            let mut n = 0_u64;
            while let Some(Reverse((row, i))) = heap.pop() {
                if n.is_multiple_of(4096) {
                    cancel.check()?;
                }
                n += 1;
                write_pair(&mut out, row)?;
                if let Some(row) = read_pair(&mut readers[i])? {
                    heap.push(Reverse((row, i)));
                }
            }
            out.flush()?;
            next.push(path);
            drop(readers);
            for p in group {
                std::fs::remove_file(p)?;
            }
        }
        runs = next;
        pass += 1;
    }
    if let Some(p) = runs.first() {
        std::fs::rename(p, output)?;
    } else {
        File::create(output)?;
    }
    Ok(bytes.saturating_mul(2))
}
pub struct Index {
    file: File,
    pub count: u64,
    pages: BTreeMap<u64, Arc<Vec<(u64, u64)>>>,
    order: VecDeque<u64>,
    capacity: usize,
}

impl Index {
    pub fn open(path: &Path, count: u64, budget: usize) -> Result<Self> {
        let file = File::open(path)?;
        if count.checked_mul(16) != Some(file.metadata()?.len()) {
            return Err(invalid("invalid pointer index length"));
        }
        Ok(Self {
            file,
            count,
            pages: BTreeMap::new(),
            order: VecDeque::new(),
            capacity: (budget / 65536).clamp(1, 128),
        })
    }
    pub fn at(&mut self, index: u64) -> Result<(u64, u64)> {
        if index >= self.count {
            return Err(invalid("pointer index out of range"));
        }
        let page = index / 4096;
        if !self.pages.contains_key(&page) {
            if self.pages.len() == self.capacity {
                self.pages.remove(&self.order.pop_front().unwrap());
            }
            self.file.seek(SeekFrom::Start(page * 4096 * 16))?;
            let n = (self.count - page * 4096).min(4096) as usize;
            let mut buffer = vec![0; n * 16];
            self.file.read_exact(&mut buffer)?;
            let rows = buffer
                .as_chunks::<16>()
                .0
                .iter()
                .map(|b| {
                    (
                        u64::from_le_bytes(b[..8].try_into().unwrap()),
                        u64::from_le_bytes(b[8..].try_into().unwrap()),
                    )
                })
                .collect();
            self.pages.insert(page, Arc::new(rows));
            self.order.push_back(page);
        }
        Ok(self.pages[&page][(index % 4096) as usize])
    }
    pub fn bound(&mut self, value: u64, upper: bool) -> Result<u64> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let key = self.at(mid)?.0;
            if key < value || (upper && key == value) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
    pub fn lookup(&mut self, address: u64) -> Result<Option<u64>> {
        let i = self.bound(address, false)?;
        if i == self.count {
            return Ok(None);
        }
        let (key, value) = self.at(i)?;
        Ok((key == address).then_some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_sort_merges_multiple_passes_with_a_tiny_run_budget() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("sorted");
        let mut expected: Vec<_> = (0..539_u64).rev().map(|i| ((i * 7919) % 8191, i)).collect();
        let mut writer = BufWriter::new(File::create(&input).unwrap());
        for &row in &expected {
            write_pair(&mut writer, row).unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        sort_pairs(&input, &output, 128, &Cancellation::default()).unwrap();
        expected.sort_unstable();
        let mut reader = BufReader::new(File::open(output).unwrap());
        for row in expected {
            assert_eq!(read_pair(&mut reader).unwrap(), Some(row));
        }
        assert_eq!(read_pair(&mut reader).unwrap(), None);
    }
}
