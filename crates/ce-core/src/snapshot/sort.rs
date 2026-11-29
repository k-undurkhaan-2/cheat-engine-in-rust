use super::format::*;
use crate::{Cancellation, Result, invalid};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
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
    use std::io::Read;
    let n = r.take(MAX_JSON + 1).read_line(&mut text)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > MAX_JSON {
        return Err(invalid("JSONL row exceeds 16 MiB"));
    }
    Ok(Some(text))
}
pub(crate) fn sort_samples(input: &Path, output: &Path, cancel: &Cancellation) -> Result<()> {
    let temp = tempfile::tempdir_in(output.parent().unwrap())?;
    let mut r = BufReader::new(File::open(input)?);
    let mut runs = Vec::new();
    loop {
        let mut rows = Vec::new();
        let mut size = 0;
        while size < 8 * 1024 * 1024 {
            let Some(s) = line(&mut r)? else { break };
            let row: SnapshotSample = serde_json::from_str(&s).map_err(json_error)?;
            size += s.len() * 2;
            rows.push((row.key, s));
        }
        if rows.is_empty() {
            break;
        }
        cancel.check()?;
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let path = temp.path().join(format!("run-{}", runs.len()));
        let mut w = BufWriter::new(File::create(&path)?);
        for (_, s) in rows {
            w.write_all(s.as_bytes())?;
        }
        w.flush()?;
        runs.push(path);
    }
    let mut pass = 0;
    while runs.len() > 1 {
        let mut next = Vec::new();
        // Small fan-in limits memory even for maximum-size values.
        for group in runs.chunks(2) {
            let path = temp.path().join(format!("merge-{pass}-{}", next.len()));
            let mut readers = group
                .iter()
                .map(|p| File::open(p).map(BufReader::new))
                .collect::<std::io::Result<Vec<_>>>()?;
            let mut heap = BinaryHeap::new();
            for (i, r) in readers.iter_mut().enumerate() {
                if let Some(s) = line(r)? {
                    let row: SnapshotSample = serde_json::from_str(&s).map_err(json_error)?;
                    heap.push(Reverse((row.key, s, i)));
                }
            }
            let mut w = BufWriter::new(File::create(&path)?);
            while let Some(Reverse((_, s, i))) = heap.pop() {
                cancel.check()?;
                w.write_all(s.as_bytes())?;
                if let Some(s) = line(&mut readers[i])? {
                    let row: SnapshotSample = serde_json::from_str(&s).map_err(json_error)?;
                    heap.push(Reverse((row.key, s, i)));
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
