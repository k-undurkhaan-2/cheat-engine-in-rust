use crate::{Diagnostic, syntax::*};
use ce_core::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};

#[derive(Clone, Debug, serde::Serialize)]
pub struct Allocation {
    pub name: String,
    pub address: u64,
    pub size: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Write {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub line: usize,
    pub binary: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThreadMode {
    Async,
    Wait { timeout_ms: Option<u64> },
}
pub(crate) struct ThreadCall {
    pub address: u64,
    pub line: usize,
    pub mode: ThreadMode,
}
pub(crate) struct Protection {
    pub address: u64,
    pub size: usize,
    pub line: usize,
}
pub(crate) struct Plan {
    pub threads: Vec<ThreadCall>,
    pub writes: Vec<Write>,
    pub protections: Vec<Protection>,
    pub locals: BTreeMap<String, u64>,
    pub publish: BTreeMap<String, u64>,
    pub reads: Vec<crate::relocate::ReadDependency>,
    pub global_publish: BTreeMap<String, u64>,
    pub global_remove: BTreeSet<String>,
}
pub(crate) struct Resources<'a> {
    pub exports: crate::execution::ExportNamespace,
    pub private: &'a mut Vec<Allocation>,
    pub globals: &'a BTreeMap<String, Allocation>,
    pub created: &'a mut Vec<Allocation>,
}
pub(crate) fn within(
    allocations: impl IntoIterator<Item = impl std::borrow::Borrow<Allocation>>,
    address: u64,
) -> bool {
    allocations.into_iter().any(|a| {
        let a = a.borrow();
        address >= a.address && address < a.address + a.size as u64
    })
}
pub(crate) fn diag(line: usize, error: impl std::fmt::Display) -> Diagnostic {
    Diagnostic::new(line, error.to_string())
}
fn bounded(value: u64, line: usize) -> AaResult<usize> {
    if value == 0 || value > MAX_BYTES as u64 {
        return Err(diag(line, "size must be 1..16 MiB"));
    }
    Ok(value as usize)
}
fn cast_numbers(text: &str, line: usize) -> AaResult<String> {
    let mut out = String::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let tail = &text[cursor..];
        let lower = tail.to_ascii_lowercase();
        if let Some(cast) = ["(int)", "(float)", "(double)"]
            .into_iter()
            .find(|v| lower.starts_with(v))
        {
            let rest = tail[cast.len()..].trim_start();
            let mut length = 0;
            let mut previous = ' ';
            for c in rest.chars() {
                if c.is_ascii_digit()
                    || c == '.'
                    || c == 'e'
                    || c == 'E'
                    || ((c == '-' || c == '+')
                        && (length == 0 || previous == 'e' || previous == 'E'))
                {
                    length += c.len_utf8();
                    previous = c;
                } else {
                    break;
                }
            }
            let literal = format!("{cast}{}", &rest[..length]);
            out.push_str(&format!("0x{:X}", number(&literal, false, line)?));
            cursor += tail.len() - rest.len() + length;
        } else {
            let c = tail.chars().next().unwrap();
            out.push(c);
            cursor += c.len_utf8();
            if c == '\'' || c == '"' {
                while cursor < text.len() {
                    let next = text[cursor..].chars().next().unwrap();
                    out.push(next);
                    cursor += next.len_utf8();
                    if next == c {
                        break;
                    }
                }
            }
        }
    }
    Ok(out)
}
fn eval(
    text: &str,
    memory: &dyn MemoryAccess,
    symbols: &BTreeMap<String, u64>,
    symbol_errors: &BTreeMap<String, String>,
    line: usize,
) -> AaResult<u64> {
    if let Some(value) = symbols.get(&text.trim().trim_matches('"').to_ascii_lowercase()) {
        return Ok(*value);
    }
    let text = cast_numbers(text, line)?;
    if let Ok(value) = number(&text, false, line) {
        return Ok(value);
    }
    let text = tokens(&text)
        .into_iter()
        .map(|token| {
            let key = token.replace('"', "").to_ascii_lowercase();
            if let Some(value) = symbols.get(&key) {
                Ok(format!("0x{value:X}"))
            } else if number(token, false, line).is_err()
                && let Some(error) = symbol_errors.get(&key)
            {
                Err(diag(line, error))
            } else {
                Ok(token.to_owned())
            }
        })
        .collect::<AaResult<String>>()?
        .replace('$', "0x");
    let shared = Arc::new(RwLock::new(symbols.clone()));
    AddressExpr::new(text)
        .resolve(memory, &shared)
        .map_err(|e| diag(line, e))
}

fn assembly_text(
    text: &str,
    symbols: &BTreeMap<String, u64>,
    symbol_errors: &BTreeMap<String, String>,
    line: usize,
) -> AaResult<String> {
    let text = cast_numbers(text, line)?;
    let mut out = String::new();
    let mut instruction = true;
    for token in tokens(&text) {
        let lower = token.to_ascii_lowercase();
        if token.trim().is_empty() {
            out.push_str(token);
            continue;
        }
        if instruction {
            out.push_str(&lower);
            if !matches!(
                lower.as_str(),
                "lock" | "rep" | "repe" | "repne" | "long" | "short"
            ) {
                instruction = false;
            }
        } else if let Some(value) = symbols.get(&lower.replace('"', "")) {
            out.push_str(&format!("0x{value:X}"));
        } else if lower.starts_with('\'') && lower.ends_with('\'') {
            let bytes = &token.as_bytes()[1..token.len() - 1];
            if bytes.len() > 8 {
                return Err(diag(
                    line,
                    "instruction string immediate exceeds eight bytes",
                ));
            }
            let mut packed = [0; 8];
            packed[..bytes.len()].copy_from_slice(bytes);
            out.push_str(&format!("0x{:X}", u64::from_le_bytes(packed)));
        } else if let Ok(value) = number(&lower, false, line) {
            out.push_str(&format!("0x{value:X}"));
        } else if lower.starts_with('"')
            && let Some(error) = symbol_errors.get(&lower.replace('"', ""))
        {
            // Double quotes denote symbol/module names in instruction operands.
            return Err(diag(line, error));
        } else {
            out.push_str(&lower);
        }
    }
    let op = out.split_whitespace().next().unwrap_or("");
    // Stable rel32 encodings avoid layout oscillation and never enlarge a patch to a far jump.
    if op.starts_with('j') && !matches!(op, "jcxz" | "jecxz" | "jrcxz") && !out.contains(" short ")
    {
        out.insert_str(0, "long ");
    }
    Ok(out)
}

fn data_bytes(
    width: usize,
    text: &str,
    memory: &dyn MemoryAccess,
    symbols: &BTreeMap<String, u64>,
    symbol_errors: &BTreeMap<String, String>,
    line: usize,
) -> AaResult<Vec<u8>> {
    let text = cast_numbers(text, line)?;
    let mut elements = Vec::new();
    let mut current = String::new();
    for token in tokens(&text) {
        if token == "," || token.trim().is_empty() {
            if !current.is_empty() {
                elements.push(std::mem::take(&mut current));
            }
        } else {
            current.push_str(token);
        }
    }
    if !current.is_empty() {
        elements.push(current);
    }
    if elements.is_empty() {
        return Err(diag(line, "empty data directive"));
    }
    let mut out = Vec::new();
    for value in elements {
        if (value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"'))
        {
            if width != 1 {
                return Err(diag(line, "string data is supported by db only"));
            }
            out.extend_from_slice(&value.as_bytes()[1..value.len() - 1]);
        } else {
            let value = eval(&value, memory, symbols, symbol_errors, line)?;
            // CE data directives keep the low bits, including signed literals.
            out.extend_from_slice(&value.to_le_bytes()[..width]);
        }
    }
    Ok(out)
}

pub(crate) fn prepare(
    memory: &Arc<dyn MemoryAccess>,
    external: &BTreeMap<String, u64>,
    source: &crate::PreparedScript,
    seed: &BTreeMap<String, u64>,
    resources: Resources<'_>,
    disabling: bool,
    cancel: &Cancellation,
) -> AaResult<Plan> {
    let Resources {
        private: allocations,
        globals,
        created,
        exports,
    } = resources;
    let filtered = crate::filter_architecture(&source.text, memory.pointer_width())?;
    let parsed = parse(&filtered)?;
    let mut symbol_errors: BTreeMap<_, _> = parsed
        .ambiguous
        .iter()
        .map(|name| {
            (
                name.clone(),
                format!("ambiguous structure field: {name}; use Name.Field"),
            )
        })
        .collect();
    for name in &exports.ambiguous {
        if !external.contains_key(name) && !seed.contains_key(name) {
            symbol_errors.insert(
                name.clone(),
                format!("ambiguous module export: {name}; use module.dll.Export"),
            );
        }
    }
    for line in &parsed.lines {
        if matches!(&line.kind, Kind::Directive(name, _) if matches!(name.as_str(), "createthread" | "createthreadandwait"))
            && memory.pointer_width() != 8
        {
            return Err(diag(
                line.number,
                "thread execution requires a native x64 target",
            ));
        }
    }
    let mut symbols = external.clone();
    for (name, address) in &exports.symbols {
        symbols.entry(name.clone()).or_insert(*address);
    }
    symbols.extend(seed.clone());
    for module in memory.modules().map_err(|e| diag(1, e))? {
        symbols
            .entry(module.name.to_ascii_lowercase())
            .or_insert(module.base);
    }
    for (name, &(value, line)) in &parsed.constants {
        if symbols.contains_key(name) && seed.get(name) != Some(&value) {
            return Err(diag(
                line,
                format!("structure symbol conflicts with existing symbol: {name}"),
            ));
        }
        symbols.insert(name.clone(), value);
    }
    let mut lines = Vec::new();
    for line in &parsed.lines {
        let kind = match &line.kind {
            Kind::Directive(name, args) => Kind::Directive(
                name.clone(),
                args.iter()
                    .enumerate()
                    .map(|(i, s)| {
                        if name == "loadbinary" && i == 1 {
                            Ok(s.clone())
                        } else {
                            expand(s, &parsed.defines, line.number)
                        }
                    })
                    .collect::<AaResult<_>>()?,
            ),
            Kind::Origin(s) => Kind::Origin(expand(s, &parsed.defines, line.number)?),
            Kind::Instruction(s) => Kind::Instruction(expand(s, &parsed.defines, line.number)?),
            Kind::Data(w, s) => Kind::Data(*w, expand(s, &parsed.defines, line.number)?),
        };
        lines.push(Line {
            number: line.number,
            kind,
        });
    }
    let mut owned = seed.clone();
    owned.extend(
        parsed
            .constants
            .iter()
            .map(|(name, &(value, _))| (name.clone(), value)),
    );
    let mut publish_names = BTreeMap::new();
    // Resolve AOBs and assertions before any allocation or write.
    for line in &lines {
        cancel.check().map_err(|e| diag(line.number, e))?;
        let Kind::Directive(name, args) = &line.kind else {
            continue;
        };
        let n = line.number;
        if name.starts_with("aobscan") {
            let key = identifier(&args[0], n)?;
            if symbols.contains_key(&key) && !seed.contains_key(&key) {
                return Err(diag(n, format!("duplicate symbol: {key}")));
            }
            let mut options = ScanOptions {
                alignment: Some(1),
                ..Default::default()
            };
            if name == "aobscanmodule" {
                options.module = Some(args[1].trim_matches('"').to_owned());
            }
            if name == "aobscanregion" {
                options.start = eval(&args[1], &**memory, &symbols, &symbol_errors, n)?;
                options.end = eval(&args[2], &**memory, &symbols, &symbol_errors, n)?;
            }
            let mut scan = ScanSession::new(memory.clone(), ValueType::Bytes, options);
            let stats = scan
                .first(ScanQuery::exact(args.last().unwrap()), cancel)
                .map_err(|e| diag(n, e))?;
            if !stats.complete {
                return Err(diag(n, "AOB scan was incomplete"));
            }
            let result = scan
                .view()
                .and_then(|v| v.page(0, 1))
                .map_err(|e| diag(n, e))?;
            let address = result
                .first()
                .ok_or_else(|| diag(n, "AOB pattern has no matches"))?
                .address;
            symbols.insert(key.clone(), address);
            owned.insert(key, address);
        } else if name == "assert" {
            let address = eval(&args[0], &**memory, &symbols, &symbol_errors, n)?;
            let pattern = BytePattern::parse(&args[1]).map_err(|e| diag(n, e))?;
            let mut bytes = vec![0; pattern.bytes.len()];
            read_exact(&**memory, address, &mut bytes).map_err(|e| diag(n, e))?;
            if !pattern.matches(&bytes) {
                return Err(diag(n, format!("assertion failed at 0x{address:X}")));
            }
        }
    }
    for line in &lines {
        let Kind::Directive(name, args) = &line.kind else {
            continue;
        };
        let n = line.number;
        match name.as_str() {
            "alloc" | "globalalloc" => {
                let global = name == "globalalloc";
                let key = identifier(&args[0], n)?;
                let size = bounded(
                    number(&args[1], true, n)
                        .or_else(|_| eval(&args[1], &**memory, &symbols, &symbol_errors, n))?,
                    n,
                )?;
                if global
                    && let Some(allocation) = globals
                        .get(&key)
                        .or_else(|| created.iter().find(|a| a.name == key))
                {
                    if allocation.size != size {
                        return Err(diag(
                            n,
                            format!(
                                "globalalloc {key} was declared with size {}, requested {size}",
                                allocation.size
                            ),
                        ));
                    }
                    if external.get(&key).is_some_and(|a| *a != allocation.address) {
                        return Err(diag(n, format!("global symbol {key} changed ownership")));
                    }
                    symbols.insert(key.clone(), allocation.address);
                    owned.insert(key, allocation.address);
                    continue;
                }
                if disabling {
                    return Err(diag(n, "disable cannot create allocations"));
                }
                if symbols.contains_key(&key) || globals.contains_key(&key) {
                    return Err(diag(n, format!("duplicate symbol: {key}")));
                }
                let total = if global {
                    globals
                        .values()
                        .chain(created.iter())
                        .map(|a| a.size)
                        .sum::<usize>()
                } else {
                    allocations.iter().map(|a| a.size).sum()
                };
                if total + size > MAX_BYTES {
                    return Err(diag(n, "total allocation exceeds 16 MiB"));
                }
                let near = args
                    .get(2)
                    .map(|s| eval(s, &**memory, &symbols, &symbol_errors, n))
                    .transpose()?;
                let address = memory
                    .allocate(size, near, PageProtection::EXECUTE_READ_WRITE)
                    .map_err(|e| diag(n, e))?;
                let allocation = Allocation {
                    name: key.clone(),
                    address,
                    size,
                };
                if global {
                    created.push(allocation);
                } else {
                    allocations.push(allocation);
                }
                checked_range(&**memory, address, size).map_err(|e| diag(n, e))?;
                if let Some(near) = near
                    && (address.abs_diff(near) > 0x7fff_0000
                        || (address + size as u64).abs_diff(near) > 0x7fff_0000)
                {
                    return Err(diag(n, "allocation is outside relative jump range"));
                }
                symbols.insert(key.clone(), address);
                owned.insert(key, address);
            }
            "dealloc" => {
                let key = identifier(&args[0], n)?;
                if globals.contains_key(&key) || created.iter().any(|a| a.name == key) {
                    return Err(diag(
                        n,
                        "dealloc cannot release globalalloc memory; use session global cleanup",
                    ));
                }
                if !disabling || !allocations.iter().any(|a| a.name == key) {
                    return Err(diag(
                        n,
                        "dealloc requires an allocation owned by this activation",
                    ));
                }
            }
            "registersymbol" => {
                let key = identifier(&args[0], n)?;
                if publish_names.insert(key.clone(), n).is_some()
                    && !globals.contains_key(&key)
                    && !created.iter().any(|a| a.name == key)
                {
                    return Err(diag(n, "duplicate registersymbol"));
                }
            }
            "unregistersymbol" => {
                let key = identifier(&args[0], n)?;
                if !globals.contains_key(&key)
                    && !created.iter().any(|a| a.name == key)
                    && (!disabling || !seed.contains_key(&key))
                {
                    return Err(diag(
                        n,
                        "unregistersymbol requires a symbol owned by this activation",
                    ));
                }
            }
            _ => {}
        }
    }
    for label in &parsed.labels {
        // Hiding a global symbol does not release its name, including in saved locals.
        if globals.contains_key(label) || (symbols.contains_key(label) && !seed.contains_key(label))
        {
            return Err(diag(1, format!("duplicate symbol: {label}")));
        }
    }
    let mut copied = BTreeMap::new();
    let mut relocated = BTreeMap::new();
    for line in &lines {
        if let Kind::Directive(name, args) = &line.kind
            && name == "readmem"
        {
            let address = eval(&args[0], &**memory, &symbols, &symbol_errors, line.number)?;
            let size = bounded(
                eval(&args[1], &**memory, &symbols, &symbol_errors, line.number)?,
                line.number,
            )?;
            let mut bytes = vec![0; size];
            read_exact(&**memory, address, &mut bytes).map_err(|e| diag(line.number, e))?;
            copied.insert(line.number, bytes);
        }
        if let Kind::Directive(name, args) = &line.kind
            && name == "reassemble"
        {
            let address = eval(&args[0], &**memory, &symbols, &symbol_errors, line.number)?;
            if within(created.iter(), address)
                || (!disabling && within(allocations.iter(), address))
            {
                return Err(diag(
                    line.number,
                    "reassemble cannot read code allocated by this operation",
                ));
            }
            relocated.insert(
                line.number,
                crate::relocate::RelocatedInstruction::read(
                    &**memory,
                    address,
                    line.number,
                    cancel,
                )?,
            );
        }
    }
    let mut previous = Vec::new();
    let mut final_writes = None;
    for _ in 0..32 {
        cancel.check().map_err(|e| diag(1, e))?;
        let mut writes = Vec::new();
        let mut cursor = None;
        let mut allocation_end = None;
        let mut placed = BTreeSet::new();
        let mut next_symbols = symbols.clone();
        let mut emitted = 0usize;
        for line in &lines {
            let n = line.number;
            if let Kind::Origin(text) = &line.kind {
                let key = text.to_ascii_lowercase();
                if parsed.labels.contains(&key) {
                    if !placed.insert(key.clone()) {
                        return Err(diag(n, "label is placed twice"));
                    }
                    next_symbols.insert(
                        key,
                        cursor.ok_or_else(|| diag(n, "label appears before an origin"))?,
                    );
                } else {
                    let origin = eval(text, &**memory, &next_symbols, &symbol_errors, n)?;
                    allocation_end = allocations
                        .iter()
                        .chain(globals.values())
                        .chain(created.iter())
                        .find(|a| origin >= a.address && origin < a.address + a.size as u64)
                        .map(|a| a.address + a.size as u64);
                    cursor = Some(origin);
                }
                continue;
            }
            let emits = matches!(&line.kind, Kind::Instruction(_) | Kind::Data(_, _))
                || matches!(&line.kind, Kind::Directive(name, _) if matches!(name.as_str(), "nops" | "readmem" | "align" | "reassemble"));
            if !emits {
                continue;
            }
            let address =
                cursor.ok_or_else(|| diag(n, "instruction or data appears before an address"))?;
            let mut lookup = next_symbols.clone();
            for label in &parsed.labels {
                lookup.entry(label.clone()).or_insert(address);
            }
            let bytes = match &line.kind {
                Kind::Data(w, s) => data_bytes(*w, s, &**memory, &lookup, &symbol_errors, n)?,
                Kind::Instruction(s) => {
                    crate::backend::assemble_with_symbol_errors(
                        (memory.pointer_width() * 8) as u32,
                        address,
                        &assembly_text(s, &lookup, &symbol_errors, n)?,
                        &lookup,
                        &symbol_errors,
                    )
                    .map_err(|e| Diagnostic { line: n, ..e })?
                    .bytes
                }
                Kind::Directive(name, args) if name == "nops" => {
                    vec![0x90; bounded(eval(&args[0], &**memory, &lookup, &symbol_errors, n)?, n)?]
                }
                Kind::Directive(name, args) if name == "align" => {
                    let literal = args[0].trim().to_ascii_lowercase();
                    let unsigned = literal
                        .strip_prefix("(int)")
                        .or_else(|| literal.strip_prefix('#'))
                        .or_else(|| literal.strip_prefix('$'))
                        .or_else(|| literal.strip_prefix("0x"))
                        .unwrap_or(&literal)
                        .trim();
                    let boundary = eval(&args[0], &**memory, &lookup, &symbol_errors, n)?;
                    if boundary == 0 || unsigned.starts_with('-') {
                        return Err(diag(n, "align boundary must be positive"));
                    }
                    let length = (boundary - address % boundary) % boundary;
                    if length > MAX_BYTES as u64 {
                        return Err(diag(n, "alignment padding exceeds 16 MiB"));
                    }
                    let fill = args
                        .get(1)
                        .map(|s| eval(s, &**memory, &lookup, &symbol_errors, n))
                        .transpose()?
                        .unwrap_or(0) as u8;
                    vec![fill; length as usize]
                }
                Kind::Directive(name, _) if name == "reassemble" => {
                    relocated[&n].encode(address)?
                }
                Kind::Directive(_, _) => copied[&n].clone(),
                _ => unreachable!(),
            };
            if bytes.is_empty() {
                continue;
            }
            emitted += bytes.len();
            if emitted > MAX_BYTES {
                return Err(diag(n, "assembled bytes exceed 16 MiB"));
            }
            checked_range(&**memory, address, bytes.len()).map_err(|e| diag(n, e))?;
            if allocation_end.is_some_and(|end| address.saturating_add(bytes.len() as u64) > end) {
                return Err(diag(n, "code exceeds its allocation"));
            }
            cursor = Some(
                address
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| diag(n, "address overflow"))?,
            );
            writes.push(Write {
                address,
                bytes,
                line: n,
                binary: false,
            });
        }
        if placed != parsed.labels {
            return Err(diag(1, "a declared label was never placed"));
        }
        if writes == previous && symbols == next_symbols {
            final_writes = Some(writes);
            break;
        }
        previous = writes;
        symbols = next_symbols;
    }
    let mut writes = final_writes.ok_or_else(|| diag(1, "assembly layout did not converge"))?;
    let mut emitted: usize = writes.iter().map(|w| w.bytes.len()).sum();
    for line in &lines {
        if let Kind::Directive(name, args) = &line.kind
            && name == "loadbinary"
        {
            let bytes = source.binaries.get(&line.number).ok_or_else(|| diag(line.number, "loadbinary requires a static dependency snapshot; Lua-generated loadbinary is unsupported"))?;
            let address = eval(&args[0], &**memory, &symbols, &symbol_errors, line.number)?;
            if bytes.is_empty() {
                continue;
            }
            emitted = emitted
                .checked_add(bytes.len())
                .ok_or_else(|| diag(line.number, "output size overflow"))?;
            if emitted > MAX_BYTES {
                return Err(diag(line.number, "assembled bytes exceed 16 MiB"));
            }
            checked_range(&**memory, address, bytes.len()).map_err(|e| diag(line.number, e))?;
            writes.push(Write {
                address,
                bytes: bytes.to_vec(),
                line: line.number,
                binary: true,
            });
        }
    }
    writes.sort_by_key(|w| w.address);
    for pair in writes.windows(2) {
        if pair[0].address + pair[0].bytes.len() as u64 > pair[1].address {
            return Err(diag(pair[1].line, "overlapping writes within script"));
        }
    }
    for write in &writes {
        for allocation in allocations
            .iter()
            .chain(globals.values())
            .chain(created.iter())
        {
            let end = write.address + write.bytes.len() as u64;
            if write.address < allocation.address + allocation.size as u64
                && end > allocation.address
                && (write.address < allocation.address
                    || end > allocation.address + allocation.size as u64)
            {
                return Err(diag(write.line, "code exceeds its allocation"));
            }
        }
    }
    let mut protections = Vec::new();
    for line in &lines {
        if let Kind::Directive(name, args) = &line.kind
            && name == "fullaccess"
        {
            protections.push(Protection {
                address: eval(&args[0], &**memory, &symbols, &symbol_errors, line.number)?,
                size: bounded(
                    eval(&args[1], &**memory, &symbols, &symbol_errors, line.number)?,
                    line.number,
                )?,
                line: line.number,
            });
        }
    }
    for label in parsed.labels {
        owned.insert(label.clone(), symbols[&label]);
    }
    let mut publish = BTreeMap::new();
    for (name, line) in publish_names {
        if globals.contains_key(&name) || created.iter().any(|a| a.name == name) {
            continue;
        }
        let address = symbols.get(&name).ok_or_else(|| {
            diag(
                line,
                symbol_errors
                    .get(&name)
                    .cloned()
                    .unwrap_or_else(|| format!("unresolved registered symbol: {name}")),
            )
        })?;
        if external.contains_key(&name) && !seed.contains_key(&name) {
            return Err(diag(1, format!("symbol already registered: {name}")));
        }
        owned.insert(name.clone(), *address);
        publish.insert(name, *address);
    }
    let mut global_publish = BTreeMap::new();
    let mut global_remove = BTreeSet::new();
    for line in &lines {
        if let Kind::Directive(name, args) = &line.kind
            && matches!(
                name.as_str(),
                "globalalloc" | "registersymbol" | "unregistersymbol"
            )
        {
            let key = identifier(&args[0], line.number)?;
            if let Some(allocation) = globals
                .get(&key)
                .or_else(|| created.iter().find(|a| a.name == key))
            {
                if external.get(&key).is_some_and(|a| *a != allocation.address) {
                    return Err(diag(
                        line.number,
                        format!("global symbol {key} changed ownership"),
                    ));
                }
                if name == "unregistersymbol" {
                    global_publish.remove(&key);
                    global_remove.insert(key);
                } else {
                    global_remove.remove(&key);
                    global_publish.insert(key, allocation.address);
                }
            }
        }
    }
    let mut threads = Vec::new();
    for line in &lines {
        if let Kind::Directive(name, args) = &line.kind
            && matches!(name.as_str(), "createthread" | "createthreadandwait")
        {
            let address = eval(&args[0], &**memory, &symbols, &symbol_errors, line.number)?;
            if address == 0 {
                return Err(diag(line.number, "thread entry must be nonzero"));
            }
            checked_range(&**memory, address, 1).map_err(|e| diag(line.number, e))?;
            let mode = if name == "createthreadandwait" {
                let timeout = args
                    .get(1)
                    .map(|s| s.trim().parse::<i64>())
                    .transpose()
                    .map_err(|_| diag(line.number, "thread timeout must be decimal milliseconds"))?
                    .unwrap_or(0);
                ThreadMode::Wait {
                    timeout_ms: (timeout > 0).then_some(timeout as u64),
                }
            } else {
                ThreadMode::Async
            };
            threads.push(ThreadCall {
                address,
                line: line.number,
                mode,
            });
        }
    }
    Ok(Plan {
        threads,
        writes,
        protections,
        locals: owned,
        publish,
        reads: relocated.into_values().map(|r| r.dependency).collect(),
        global_publish,
        global_remove,
    })
}
