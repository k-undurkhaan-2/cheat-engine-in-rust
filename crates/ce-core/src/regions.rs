//! Read-only region observations shared by snapshot capture and native callers.
use crate::*;
use serde::{Deserialize, Serialize};

const MAX_METADATA: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RegionRange {
    #[serde(with = "crate::snapshot::hex")]
    pub start: u64,
    #[serde(with = "crate::snapshot::hex")]
    pub end: u64,
}
impl RegionRange {
    pub fn validate(&self, width: usize) -> Result<()> {
        if ![4, 8].contains(&width)
            || self.start >= self.end
            || (width == 4 && self.end > 1_u64 << 32)
        {
            return Err(invalid(
                "invalid region query range or target pointer width",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegionQueryError {
    #[serde(with = "crate::snapshot::hex")]
    pub query_address: u64,
    #[serde(with = "crate::snapshot::hex")]
    pub start: u64,
    #[serde(with = "crate::snapshot::hex")]
    pub end: u64,
    pub win32_code: Option<u32>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegionQueryInfo {
    pub started_us: u64,
    pub finished_us: u64,
    pub errors: Vec<RegionQueryError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionQueryResult {
    pub regions: Vec<MemoryRegion>,
    #[serde(flatten)]
    pub query: RegionQueryInfo,
    pub complete: bool,
}

fn check(memory: &dyn MemoryAccess, cancel: &Cancellation) -> Result<()> {
    cancel.check()?;
    if !memory.is_alive() {
        return Err(Error::ProcessExited);
    }
    Ok(())
}

pub fn validate_region(region: &MemoryRegion, width: usize) -> Result<u64> {
    let end = region
        .base
        .checked_add(region.size)
        .ok_or_else(|| invalid("region overflow"))?;
    RegionRange {
        start: region.base,
        end,
    }
    .validate(width)?;
    let raw = region
        .win32
        .ok_or_else(|| invalid("missing Win32 region metadata"))?;
    if raw.valid_fields != raw.expected_valid_fields()
        || (width == 4
            && raw.valid_fields & Win32RegionMetadata::ALLOCATION_BASE != 0
            && raw.allocation_base >= 1_u64 << 32)
        || (raw.valid_fields & Win32RegionMetadata::ALLOCATION_BASE != 0
            && raw.allocation_base > region.base)
    {
        return Err(invalid(
            "invalid Win32 region field validity or allocation base",
        ));
    }
    let derived = MemoryRegion::from_win32(region.base, region.size, raw);
    if (
        region.readable,
        region.writable,
        region.executable,
        region.copy_on_write,
        region.kind,
    ) != (
        derived.readable,
        derived.writable,
        derived.executable,
        derived.copy_on_write,
        derived.kind,
    ) {
        return Err(invalid("region attributes disagree with Win32 metadata"));
    }
    Ok(end)
}

fn account(value: &impl Serialize, used: &mut usize) -> Result<()> {
    *used += serde_json::to_vec(value)
        .map_err(|e| invalid(e.to_string()))?
        .len();
    if *used > MAX_METADATA {
        return Err(invalid("region metadata exceeds 16 MiB"));
    }
    Ok(())
}

/// Collect sorted (possibly overlapping) selections without materializing them.
/// Walking from zero preserves full boundaries, including the beginning of free regions.
pub fn query_regions_sorted(
    memory: &dyn MemoryAccess,
    ranges: impl IntoIterator<Item = Result<RegionRange>>,
    cancel: &Cancellation,
) -> Result<RegionQueryResult> {
    check(memory, cancel)?;
    let mut result = RegionQueryResult {
        regions: Vec::new(),
        query: RegionQueryInfo {
            started_us: unix_micros(),
            ..Default::default()
        },
        complete: true,
    };
    let mut cursor = 0;
    let mut previous_start = 0;
    let mut last_region: Option<MemoryRegion> = None;
    let mut failure: Option<(u64, Option<u32>, String)> = None;
    let mut metadata_bytes = 0;
    for range in ranges {
        check(memory, cancel)?;
        let range = range?;
        range.validate(memory.pointer_width())?;
        if range.start < previous_start {
            return Err(invalid("region selections must be sorted by start"));
        }
        previous_start = range.start;
        // A previous window may already have observed the region containing this window.
        if let Some(region) = &last_region
            && region.base < range.end
            && cursor > range.start
            && result.regions.last().is_none_or(|r| r.base != region.base)
        {
            account(region, &mut metadata_bytes)?;
            result.regions.push(region.clone());
        }
        while cursor < range.end && failure.is_none() {
            check(memory, cancel)?;
            let observation = memory.query_region(cursor).and_then(|region| {
                let end = validate_region(&region, memory.pointer_width())?;
                if region.base != cursor || end <= cursor {
                    return Err(invalid(
                        "region query did not preserve the next full boundary",
                    ));
                }
                Ok((region, end))
            });
            check(memory, cancel)?;
            match observation {
                Ok((region, end)) => {
                    if region.base < range.end && end > range.start {
                        account(&region, &mut metadata_bytes)?;
                        result.regions.push(region.clone());
                    }
                    cursor = end;
                    last_region = Some(region);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(Error::ProcessExited) => return Err(Error::ProcessExited),
                Err(error) => {
                    let code = match &error {
                        Error::Memory { code, .. } => Some(*code),
                        _ => None,
                    };
                    failure = Some((cursor, code, error.to_string()));
                    result.complete = false;
                }
            }
        }
        if let Some((query_address, win32_code, reason)) = &failure {
            let start = range.start.max(cursor);
            if start < range.end {
                if let Some(last) = result.query.errors.last_mut()
                    && start <= last.end
                {
                    last.end = last.end.max(range.end);
                } else {
                    let error = RegionQueryError {
                        query_address: *query_address,
                        start,
                        end: range.end,
                        win32_code: *win32_code,
                        reason: reason.clone(),
                    };
                    account(&error, &mut metadata_bytes)?;
                    result.query.errors.push(error);
                }
            }
        }
    }
    check(memory, cancel)?;
    result.query.finished_us = unix_micros().max(result.query.started_us);
    Ok(result)
}

/// Batch API: validate and normalize arbitrary requested ranges before observing memory.
pub fn query_regions(
    memory: &dyn MemoryAccess,
    mut ranges: Vec<RegionRange>,
    cancel: &Cancellation,
) -> Result<RegionQueryResult> {
    cancel.check()?;
    for range in &ranges {
        cancel.check()?;
        range.validate(memory.pointer_width())?;
    }
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut retained = 0;
    for index in 0..ranges.len() {
        let range = ranges[index];
        if retained > 0 && range.start <= ranges[retained - 1].end {
            ranges[retained - 1].end = ranges[retained - 1].end.max(range.end);
        } else {
            ranges[retained] = range;
            retained += 1;
        }
    }
    ranges.truncate(retained);
    query_regions_sorted(memory, ranges.into_iter().map(Ok), cancel)
}

/// Verify that observations and explicit gaps exactly account for all selected windows.
pub fn validate_region_coverage(
    regions: &[MemoryRegion],
    query: &RegionQueryInfo,
    ranges: impl IntoIterator<Item = Result<RegionRange>>,
    width: usize,
) -> Result<()> {
    if query.started_us > query.finished_us {
        return Err(invalid("invalid region query times"));
    }
    let mut previous_end = 0;
    for region in regions {
        if region.base < previous_end {
            return Err(invalid("overlapping or unordered regions"));
        }
        previous_end = validate_region(region, width)?;
    }
    previous_end = 0;
    for error in &query.errors {
        RegionRange {
            start: error.start,
            end: error.end,
        }
        .validate(width)?;
        if error.start < previous_end
            || error.query_address > error.start
            || error.reason.is_empty()
        {
            return Err(invalid("invalid region query gap"));
        }
        previous_end = error.end;
        let i = regions.partition_point(|r| r.base + r.size <= error.start);
        if regions.get(i).is_some_and(|r| r.base < error.end) {
            return Err(invalid("region query gap overlaps an observed region"));
        }
    }
    let mut used_regions = vec![false; regions.len()];
    let mut error_coverage = vec![0_u64; query.errors.len()];
    let mut previous_start = 0;
    for range in ranges {
        let range = range?;
        range.validate(width)?;
        if range.start < previous_start {
            return Err(invalid("unordered region selections"));
        }
        previous_start = range.start;
        let mut at = range.start;
        let mut i = regions.partition_point(|r| r.base + r.size <= at);
        let mut j = query.errors.partition_point(|e| e.end <= at);
        while at < range.end {
            let region = regions.get(i);
            let error = query.errors.get(j);
            if region.is_some_and(|r| r.base <= at && at < r.base + r.size) {
                let region = region.unwrap();
                used_regions[i] = true;
                at = range.end.min(region.base + region.size);
                i += 1;
            } else if error.is_some_and(|e| e.start <= at && at < e.end) {
                let error = error.unwrap();
                let covered = error_coverage[j].max(error.start);
                if at > covered {
                    return Err(invalid("region query gap includes unselected bytes"));
                }
                at = range.end.min(error.end);
                error_coverage[j] = covered.max(at);
                j += 1;
            } else {
                return Err(invalid("selected window has unaccounted region metadata"));
            }
        }
    }
    if used_regions.contains(&false)
        || query
            .errors
            .iter()
            .zip(error_coverage)
            .any(|(e, end)| e.end != end)
    {
        return Err(invalid(
            "region metadata includes unselected observations or gaps",
        ));
    }
    Ok(())
}
