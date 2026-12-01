use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSample {
    #[serde(with = "crate::snapshot::hex")]
    pub address: u64,
    pub value_type: ValueType,
    pub bytes: Vec<u8>,
}
pub(super) struct DenseCache {
    block: usize,
    data: Vec<u8>,
    mask: Vec<u8>,
    ranks: Vec<u64>,
}
impl ScanView {
    pub fn page(&self, offset: u64, limit: usize) -> Result<Vec<ScanResult>> {
        Ok(self
            .raw_page(offset, limit)?
            .into_iter()
            .map(|s| ScanResult {
                address: s.address,
                value: s.value_type.format(&s.bytes),
            })
            .collect())
    }
    pub fn raw_page(&self, offset: u64, limit: usize) -> Result<Vec<ScanSample>> {
        if limit > 100_000
            || limit
                .checked_mul(self.0.metadata.width)
                .is_none_or(|n| n > 64 * 1024 * 1024)
        {
            return Err(invalid("page exceeds 100000 records or 64 MiB of values"));
        }
        if limit == 0 || offset >= self.0.stats.matches {
            return Ok(Vec::new());
        }
        let g = &self.0;
        let width = g.metadata.width;
        let first = g.cumulative.partition_point(|&end| end <= offset);
        let mut skip = offset
            - if first == 0 {
                0
            } else {
                g.cumulative[first - 1]
            };
        let mut out = Vec::new();
        for index in first..g.blocks.len() {
            let block = &g.blocks[index];
            if block.matches == 0 {
                continue;
            }
            let count = (limit - out.len()).min((block.matches - skip) as usize);
            if matches!(block.storage, SnapshotStorage::Sparse) {
                let mut file = std::io::BufReader::new(open_snapshot(g.directory.path(), block)?);
                file.seek(SeekFrom::Current((skip * (8 + width) as u64) as i64))?;
                let mut record = vec![0; 8 + width];
                for _ in 0..count {
                    file.read_exact(&mut record)?;
                    let i = sparse_offset(&record, block, width)?;
                    out.push(ScanSample {
                        address: block.base + i as u64,
                        value_type: g.metadata.value_type,
                        bytes: record[8..].to_vec(),
                    });
                }
            } else {
                let mut cache = g
                    .page_cache
                    .lock()
                    .map_err(|_| invalid("scan page cache lock"))?;
                if cache.as_ref().is_none_or(|c| c.block != index) {
                    let mut file = open_snapshot(g.directory.path(), block)?;
                    let mut data = vec![0; block.read_len];
                    let mut mask = vec![0; block.body.div_ceil(8)];
                    file.read_exact(&mut data)?;
                    file.read_exact(&mut mask)?;
                    let mut sum = 0;
                    let ranks = mask
                        .chunks(512)
                        .map(|chunk| {
                            let before = sum;
                            sum += chunk.iter().map(|b| b.count_ones() as u64).sum::<u64>();
                            before
                        })
                        .collect();
                    *cache = Some(DenseCache {
                        block: index,
                        data,
                        mask,
                        ranks,
                    });
                }
                let cache = cache.as_ref().expect("populated cache");
                let rank = cache
                    .ranks
                    .partition_point(|&n| n <= skip)
                    .saturating_sub(1);
                let base = rank * 512;
                for i in candidate_offsets(&cache.mask[base..])
                    .skip((skip - cache.ranks[rank]) as usize)
                    .take(count)
                {
                    let i = i + base * 8;
                    out.push(ScanSample {
                        address: block.base + i as u64,
                        value_type: g.metadata.value_type,
                        bytes: cache.data[i..i + width].to_vec(),
                    });
                }
            }
            skip = 0;
            if out.len() == limit {
                break;
            }
        }
        Ok(out)
    }
}
