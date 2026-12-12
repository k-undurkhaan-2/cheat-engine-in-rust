use crate::{
    Diagnostic,
    source::{Lexer, SourceLine},
    syntax::{AaResult, identifier},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(crate) struct Structures {
    pub text: String,
    pub constants: BTreeMap<String, (u64, usize)>,
    pub ambiguous: BTreeSet<String>,
}
struct Definition {
    name: String,
    line: usize,
    size: u64,
    fields: BTreeSet<String>,
}

/// Structure declarations describe offsets only; they never allocate or emit bytes.
pub(crate) fn extract(source: &str) -> AaResult<Structures> {
    let mut result = Structures::default();
    let mut lexer = Lexer::default();
    let mut current: Option<Definition> = None;
    let mut names = BTreeSet::new();
    let mut short: BTreeMap<String, Option<(u64, usize)>> = BTreeMap::new();
    for (index, raw) in source.lines().enumerate() {
        let line = index + 1;
        let kind = lexer.line(raw);
        let text = match &kind {
            SourceLine::Asm(text) => text.trim(),
            _ => raw.trim(),
        };
        let (op, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let op = op.to_ascii_lowercase();
        if op == "struct" {
            if current.is_some() {
                return Err(Diagnostic::new(line, "nested structure definition"));
            }
            let name = identifier(rest, line)?;
            if !names.insert(name.clone()) {
                return Err(Diagnostic::new(
                    line,
                    format!("duplicate structure: {name}"),
                ));
            }
            current = Some(Definition {
                name,
                line,
                size: 0,
                fields: BTreeSet::new(),
            });
        } else if matches!(op.as_str(), "ends" | "endstruct") {
            if !rest.trim().is_empty() {
                return Err(Diagnostic::new(
                    line,
                    "structure terminator takes no arguments",
                ));
            }
            let def = current
                .take()
                .ok_or_else(|| Diagnostic::new(line, "structure terminator without struct"))?;
            insert(
                &mut result.constants,
                format!("{}_size", def.name),
                def.size,
                def.line,
            )?;
        } else if let Some(def) = &mut current {
            if !text.is_empty() {
                let mut data = text;
                if let Some((label, tail)) = text.split_once(':') {
                    let field = identifier(label, line)?;
                    if !def.fields.insert(field.clone()) {
                        return Err(Diagnostic::new(
                            line,
                            format!("duplicate structure field: {}.{field}", def.name),
                        ));
                    }
                    insert(
                        &mut result.constants,
                        format!("{}.{field}", def.name),
                        def.size,
                        line,
                    )?;
                    short
                        .entry(field)
                        .and_modify(|value| *value = None)
                        .or_insert(Some((def.size, line)));
                    data = tail.trim();
                }
                if !data.is_empty() {
                    let (op, args) = data.split_once(char::is_whitespace).unwrap_or((data, ""));
                    let op = op.to_ascii_lowercase();
                    let width: u64 = match op.as_str() {
                        "db" | "resb" => 1,
                        "dw" | "resw" => 2,
                        "dd" | "resd" => 4,
                        "dq" | "resq" => 8,
                        _ => {
                            return Err(Diagnostic::new(
                                line,
                                "structures accept placeholder data and resb/resw/resd/resq only",
                            ));
                        }
                    };
                    let count = if op.starts_with("res") {
                        args.trim().parse::<u64>().map_err(|_| {
                            Diagnostic::new(
                                line,
                                "structure reserve count must be an unsigned decimal integer",
                            )
                        })?
                    } else {
                        if !args
                            .chars()
                            .all(|c| c == '?' || c == ',' || c.is_whitespace())
                            || !args.contains('?')
                        {
                            return Err(Diagnostic::new(
                                line,
                                "structure data requires '?' placeholders",
                            ));
                        }
                        args.chars().filter(|&c| c == '?').count() as u64
                    };
                    def.size = count
                        .checked_mul(width)
                        .and_then(|n| def.size.checked_add(n))
                        .ok_or_else(|| Diagnostic::new(line, "structure size overflow"))?;
                }
            }
        } else {
            result.text.push_str(raw);
        }
        result.text.push('\n');
    }
    if let Some(def) = current {
        return Err(Diagnostic::new(def.line, "unclosed structure definition"));
    }
    for (field, value) in short {
        if let Some((value, line)) = value {
            insert(&mut result.constants, field, value, line)?;
        } else {
            result.ambiguous.insert(field);
        }
    }
    Ok(result)
}
fn insert(
    map: &mut BTreeMap<String, (u64, usize)>,
    name: String,
    value: u64,
    line: usize,
) -> AaResult<()> {
    if map.insert(name.clone(), (value, line)).is_some() {
        return Err(Diagnostic::new(
            line,
            format!("duplicate structure symbol: {name}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets_aliases_and_decimal_reserves() {
        let result = extract("struct Object\nTag: db ??, ?\nCount:\ndw ?\nItems: resd 10\nTail: dq ?\nends\n10000:\ndd Object_size").unwrap();
        for (name, value) in [
            ("object.tag", 0),
            ("count", 3),
            ("object.items", 5),
            ("tail", 45),
            ("object_size", 53),
        ] {
            assert_eq!(result.constants[name].0, value, "{name}");
        }
        assert_eq!(
            result.text.lines().position(|line| line == "10000:"),
            Some(7)
        );
    }
    #[test]
    fn field_diagnostics_and_qualified_duplicates() {
        let result =
            extract("struct One\nValue: dd ?\nends\nstruct Two\nValue: dq ?\nendstruct").unwrap();
        assert!(result.ambiguous.contains("value"));
        assert!(!result.constants.contains_key("value"));
        assert_eq!(result.constants["one.value"].0, 0);
        for (source, message) in [
            (
                "struct A\nX: db ?\nx: db ?\nends",
                "duplicate structure field",
            ),
            ("struct A\nstruct B", "nested"),
            ("struct A\ndb 1\nends", "placeholders"),
            ("struct A\nresq 18446744073709551615\nends", "overflow"),
            (
                "struct A\nresb 18446744073709551615\ndb ?\nends",
                "overflow",
            ),
            ("struct A", "unclosed"),
            ("ends", "without struct"),
            ("struct A\nresb -1\nends", "unsigned decimal"),
        ] {
            assert!(
                extract(source).err().unwrap().message.contains(message),
                "{source}"
            );
        }
    }
    #[test]
    fn structure_constants_are_resolved_without_allocation_in_both_architectures() {
        for width in [4, 8] {
            let memory = crate::tests::Memory::new(width);
            let mut engine = crate::tests::engine(&memory);
            let source = "struct Pair\nFirst: dd ?\nSecond: dq ?\nends\n10000:\ndd Pair.First, Second, Pair_size";
            let handle = engine
                .enable(source, source, &ce_core::Cancellation::default())
                .unwrap();
            assert_eq!(
                memory.bytes(0x10000, 12),
                [0, 0, 0, 0, 4, 0, 0, 0, 12, 0, 0, 0]
            );
            assert!(engine.list()[0].allocations.is_empty());
            engine
                .disable(handle, None, &ce_core::Cancellation::default())
                .unwrap();
            assert_eq!(memory.bytes(0x10000, 12), [0x90; 12]);
            let allocated =
                "struct Pair\nFirst: dd ?\nSecond: dq ?\nends\nalloc(instance,Pair_size)";
            let handle = engine
                .enable(allocated, allocated, &ce_core::Cancellation::default())
                .unwrap();
            assert_eq!(engine.list()[0].allocations[0].size, 12);
            engine
                .disable(handle, None, &ce_core::Cancellation::default())
                .unwrap();
            let definitions = "struct One\nValue: dd ?\nends\nstruct Two\nValue: dq ?\nends\n";
            engine
                .check(
                    &format!("{definitions}10000:\ndd One.Value, Two.Value"),
                    &ce_core::Cancellation::default(),
                )
                .unwrap();
            let error = engine
                .check(
                    &format!("{definitions}10000:\ndd Value"),
                    &ce_core::Cancellation::default(),
                )
                .unwrap_err();
            assert!(error.message.contains("ambiguous structure field"));
            assert!(
                engine
                    .check(
                        "struct X\nField: dd ?\nends\ndefine(field,10)",
                        &ce_core::Cancellation::default()
                    )
                    .unwrap_err()
                    .message
                    .contains("duplicate symbol")
            );
        }
    }

    #[test]
    fn structure_aliases_do_not_replace_registered_symbols() {
        let memory = crate::tests::Memory::new(8);
        let symbols = std::sync::Arc::new(std::sync::RwLock::new(BTreeMap::from([(
            "field".into(),
            99,
        )])));
        let mut engine = crate::Engine::new(memory, symbols.clone());
        let error = engine
            .check(
                "struct Item\nField: dd ?\nends",
                &ce_core::Cancellation::default(),
            )
            .unwrap_err();
        assert!(error.message.contains("conflicts with existing symbol"));
        assert_eq!(symbols.read().unwrap()["field"], 99);
    }

    #[test]
    fn ambiguous_fields_are_checked_only_when_referenced() {
        for width in [4, 8] {
            let memory = crate::tests::Memory::new(width);
            let mut engine = crate::tests::engine(&memory);
            let definitions = "struct One\nShared: db ?\nadd: db ?\nends\nstruct Two\nShared: db ?\nadd: db ?\nends\n";
            let script = format!("{definitions}10000:\ndb \"Shared\"\nadd eax,1");
            let handle = engine
                .enable(&script, &script, &ce_core::Cancellation::default())
                .unwrap();
            assert_eq!(
                memory.bytes(0x10000, 9),
                [b'S', b'h', b'a', b'r', b'e', b'd', 0x83, 0xc0, 1]
            );
            engine
                .disable(handle, None, &ce_core::Cancellation::default())
                .unwrap();
            for reference in ["dd Shared", "mov eax,Shared"] {
                let error = engine
                    .check(
                        &format!("{definitions}10000:\n{reference}"),
                        &ce_core::Cancellation::default(),
                    )
                    .unwrap_err();
                assert_eq!(error.line, 10);
                assert!(error.message.contains("ambiguous structure field: shared"));
            }
        }
    }
}
