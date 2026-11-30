use super::format::*;
use crate::{Cancellation, Result, invalid};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) fn sort_selection(
    input: &Path,
    output: &Path,
    budget: usize,
    cancel: &Cancellation,
) -> Result<()> {
    let temporary = tempfile::tempdir_in(output.parent().unwrap())?;
    let mut reader = BufReader::new(File::open(input)?);
    let capacity = (budget / 192).max(1);
    let mut runs = Vec::new();
    loop {
        cancel.check()?;
        let mut rows = Vec::with_capacity(capacity.min(65536));
        while rows.len() < capacity {
            match Selection::read(&mut reader)? {
                Some(r) => rows.push(r),
                None => break,
            }
        }
        if rows.is_empty() {
            break;
        }
        rows.sort_unstable();
        let path = temporary.path().join(format!("run-{}", runs.len()));
        let mut w = BufWriter::new(File::create(&path)?);
        for r in rows {
            r.write(&mut w)?;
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
            merge_selection(group, &path, cancel)?;
            next.push(path);
            for old in group {
                std::fs::remove_file(old)?;
            }
        }
        runs = next;
        pass += 1;
    }
    if let Some(path) = runs.first() {
        std::fs::rename(path, output)?;
    } else {
        File::create(output)?;
    }
    Ok(())
}
fn merge_selection(paths: &[PathBuf], output: &Path, cancel: &Cancellation) -> Result<()> {
    let mut readers = paths
        .iter()
        .map(|p| File::open(p).map(BufReader::new))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut heap = BinaryHeap::new();
    for (i, r) in readers.iter_mut().enumerate() {
        if let Some(row) = Selection::read(r)? {
            heap.push(Reverse((row, i)));
        }
    }
    let mut w = BufWriter::new(File::create(output)?);
    let mut n = 0;
    while let Some(Reverse((row, i))) = heap.pop() {
        if n % 4096 == 0 {
            cancel.check()?;
        }
        n += 1;
        row.write(&mut w)?;
        if let Some(row) = Selection::read(&mut readers[i])? {
            heap.push(Reverse((row, i)));
        }
    }
    w.flush()?;
    Ok(())
}

pub(crate) fn line(r: &mut impl BufRead) -> Result<Option<String>> {
    let mut text = String::new();
    // take() also bounds a malicious unterminated JSONL record.
    let n = r.take(MAX_JSON + 1).read_line(&mut text)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > MAX_JSON {
        return Err(invalid("JSONL row exceeds 16 MiB"));
    }
    Ok(Some(text))
}
// Sort only keys and locations. Sample JSON can exceed the metadata row limit,
// and keeping payloads in merge heaps multiplies memory use for wide values.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SampleRef {
    pub key: String,
    pub offset: u64,
    pub length: u64,
}
impl SampleRef {
    pub fn write(&self, writer: &mut impl Write) -> Result<()> {
        if self.key.len() as u64 > MAX_JSON {
            return Err(invalid("diff key exceeds metadata limit"));
        }
        writer.write_all(&(self.key.len() as u64).to_le_bytes())?;
        writer.write_all(&self.offset.to_le_bytes())?;
        writer.write_all(&self.length.to_le_bytes())?;
        writer.write_all(self.key.as_bytes())?;
        Ok(())
    }
    pub fn read(reader: &mut impl Read) -> Result<Option<Self>> {
        let mut header = [0; 24];
        if reader.read(&mut header[..1])? == 0 {
            return Ok(None);
        }
        reader.read_exact(&mut header[1..])?;
        let size = u64::from_le_bytes(header[..8].try_into().unwrap());
        if size > MAX_JSON {
            return Err(invalid("diff key exceeds metadata limit"));
        }
        let mut key = vec![0; size as usize];
        reader.read_exact(&mut key)?;
        Ok(Some(Self {
            key: String::from_utf8(key).map_err(|_| invalid("invalid diff key"))?,
            offset: u64::from_le_bytes(header[8..16].try_into().unwrap()),
            length: u64::from_le_bytes(header[16..].try_into().unwrap()),
        }))
    }
}

pub(crate) fn sort_sample_refs(input: &Path, output: &Path, cancel: &Cancellation) -> Result<()> {
    sort_sample_refs_with_budget(input, output, 8 * 1024 * 1024, cancel)
}
pub(crate) fn sort_sample_refs_with_budget(
    input: &Path,
    output: &Path,
    budget: usize,
    cancel: &Cancellation,
) -> Result<()> {
    let temp = tempfile::tempdir_in(output.parent().unwrap())?;
    let mut r = BufReader::new(File::open(input)?);
    let mut runs = Vec::new();
    loop {
        let mut rows = Vec::new();
        let mut size = 0;
        while size < budget {
            cancel.check()?;
            let Some(row) = SampleRef::read(&mut r)? else {
                break;
            };
            size += row.key.capacity() + 2 * std::mem::size_of::<SampleRef>();
            rows.push(row);
        }
        if rows.is_empty() {
            break;
        }
        cancel.check()?;
        rows.sort_unstable();
        let path = temp.path().join(format!("run-{}", runs.len()));
        let mut w = BufWriter::new(File::create(&path)?);
        for row in rows {
            row.write(&mut w)?;
        }
        w.flush()?;
        runs.push(path);
    }
    let mut pass = 0;
    while runs.len() > 1 {
        let mut next = Vec::new();
        // Source IDs can themselves approach the metadata limit.
        for group in runs.chunks(2) {
            let path = temp.path().join(format!("merge-{pass}-{}", next.len()));
            let mut readers = group
                .iter()
                .map(|p| File::open(p).map(BufReader::new))
                .collect::<std::io::Result<Vec<_>>>()?;
            let mut heap = BinaryHeap::new();
            for (i, r) in readers.iter_mut().enumerate() {
                if let Some(row) = SampleRef::read(r)? {
                    heap.push(Reverse((row, i)));
                }
            }
            let mut w = BufWriter::new(File::create(&path)?);
            while let Some(Reverse((row, i))) = heap.pop() {
                cancel.check()?;
                row.write(&mut w)?;
                // Release the old key before reading the next potentially large one.
                drop(row);
                if let Some(row) = SampleRef::read(&mut readers[i])? {
                    heap.push(Reverse((row, i)));
                }
            }
            w.flush()?;
            next.push(path);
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sample_refs_merge_without_loading_payloads_and_preserve_duplicate_keys() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        let mut rows = (0..17)
            .rev()
            .map(|i| SampleRef {
                key: format!("key-{:02}", i / 2),
                offset: i * MAX_JSON * 32,
                length: MAX_JSON * 32,
            })
            .collect::<Vec<_>>();
        let mut writer = File::create(&input).unwrap();
        for row in &rows {
            row.write(&mut writer).unwrap();
        }
        drop(writer);
        // One row per run forces five merge passes. No payload file is needed.
        sort_sample_refs_with_budget(&input, &output, 1, &Cancellation::default()).unwrap();
        rows.sort_unstable();
        let mut reader = File::open(output).unwrap();
        for expected in rows {
            assert_eq!(SampleRef::read(&mut reader).unwrap(), Some(expected));
        }
        assert_eq!(SampleRef::read(&mut reader).unwrap(), None);
    }

    #[test]
    fn diff_indexes_and_external_jsonl_keep_their_bounds() {
        let oversized = (MAX_JSON + 1).to_le_bytes();
        let mut header = [0; 24];
        header[..8].copy_from_slice(&oversized);
        assert!(SampleRef::read(&mut header.as_slice()).is_err());
        assert!(SampleRef::read(&mut &[0_u8; 23][..]).is_err());
        header[..8].copy_from_slice(&1_u64.to_le_bytes());
        assert!(SampleRef::read(&mut header.as_slice()).is_err());
        let oversized_row = vec![b' '; MAX_JSON as usize + 1];
        assert!(line(&mut oversized_row.as_slice()).is_err());
        assert!(line(&mut &b"{}\n"[..]).unwrap().is_some());
    }

    #[test]
    fn selection_merge_spills_across_multiple_passes_and_preserves_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        let mut rows = Vec::new();
        for i in (0..150).rev() {
            rows.push(Selection {
                address: 0x1000 + i / 2,
                ty: 0,
                width: 1,
                source: i,
                start: 0x1000 + i / 2,
                length: 1,
            });
        }
        rows.push(rows[0]);
        let mut writer = File::create(&input).unwrap();
        for row in &rows {
            row.write(&mut writer).unwrap();
        }
        drop(writer);
        // Capacity one forces >32 runs and two merge passes.
        sort_selection(&input, &output, 192, &Cancellation::default()).unwrap();
        rows.sort_unstable();
        let mut reader = File::open(output).unwrap();
        for expected in rows {
            assert_eq!(Selection::read(&mut reader).unwrap(), Some(expected));
        }
        assert_eq!(Selection::read(&mut reader).unwrap(), None);
    }
}
