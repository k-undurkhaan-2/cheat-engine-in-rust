use crate::{AddressExpr, Result, ValueType, invalid};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::OnceLock,
};
use xmltree::{Element, XMLNode};

#[derive(Clone)]
pub struct CheatTable {
    root: Element,
    index: OnceLock<std::result::Result<TableIndex, String>>,
    source_path: Option<PathBuf>,
}
#[derive(Clone)]
struct TableIndex {
    records: Vec<MemoryRecord>,
    ids: BTreeMap<u32, usize>,
}
#[derive(Debug, Clone, Serialize)]
pub struct MemoryRecord {
    pub id: u32,
    pub parent: Option<u32>,
    pub description: String,
    pub address: AddressExpr,
    pub value_type: Option<ValueType>,
    pub length: usize,
    pub group: bool,
    pub script: Option<String>,
    pub unsupported: Option<String>,
}
impl MemoryRecord {
    pub fn ensure_supported(&self) -> Result<()> {
        if let Some(reason) = &self.unsupported {
            Err(crate::Error::Unsupported(reason.clone()))
        } else {
            Ok(())
        }
    }
}
fn text(node: &Element, name: &str) -> Option<String> {
    node.get_child(name)
        .and_then(Element::get_text)
        .map(|s| s.into_owned())
}
fn put(node: &mut Element, name: &str, value: impl ToString) {
    let value = value.to_string();
    if let Some(child) = node.get_mut_child(name) {
        child.children = vec![XMLNode::Text(value)];
    } else {
        let mut child = Element::new(name);
        child.children.push(XMLNode::Text(value));
        node.children.push(XMLNode::Element(child));
    }
}
impl Default for CheatTable {
    fn default() -> Self {
        let mut root = Element::new("CheatTable");
        root.attributes
            .insert("CheatEngineTableVersion".into(), "45".into());
        root.children
            .push(XMLNode::Element(Element::new("CheatEntries")));
        Self {
            root,
            index: OnceLock::new(),
            source_path: None,
        }
    }
}
impl CheatTable {
    pub(crate) fn write_entry(
        &mut self,
        id: u32,
        exported_id: u32,
        output: &mut impl std::io::Write,
    ) -> Result<()> {
        let entry = find_mut(&mut self.root, id).ok_or_else(|| invalid("entry not found"))?;
        put(entry, "ID", exported_id);
        let result = entry
            .write_with_config(
                output,
                xmltree::EmitterConfig::new()
                    .perform_indent(true)
                    .write_document_declaration(false),
            )
            .map_err(|e| invalid(e.to_string()));
        self.index.take();
        result
    }
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = std::fs::canonicalize(path)?;
        let mut table = Self::parse(&std::fs::read_to_string(&path)?)?;
        table.source_path = Some(path);
        Ok(table)
    }
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }
    pub fn parse(xml: &str) -> Result<Self> {
        if xml.contains("<!DOCTYPE") || xml.contains("<!ENTITY") {
            return Err(invalid("CT document type declarations are not supported"));
        }
        let root = Element::parse(xml.as_bytes()).map_err(|e| invalid(e.to_string()))?;
        if root.name != "CheatTable" {
            return Err(invalid("expected CheatTable XML root"));
        }
        let table = Self {
            root,
            index: OnceLock::new(),
            source_path: None,
        };
        let records = table.records()?;
        let mut ids = std::collections::BTreeSet::new();
        for record in records {
            if !ids.insert(record.id) {
                return Err(invalid("duplicate CT entry ID"));
            }
        }
        Ok(table)
    }
    pub fn to_xml(&self) -> Result<String> {
        let mut bytes = Vec::new();
        self.root
            .write_with_config(
                &mut bytes,
                xmltree::EmitterConfig::new().perform_indent(true),
            )
            .map_err(|e| invalid(e.to_string()))?;
        String::from_utf8(bytes).map_err(|e| invalid(e.to_string()))
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        use std::io::Write;
        let path = path.as_ref();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(self.to_xml()?.as_bytes())?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
    pub fn lua_script(&self) -> String {
        text(&self.root, "LuaScript").unwrap_or_default()
    }
    pub fn records(&self) -> Result<Vec<MemoryRecord>> {
        Ok(self.index()?.records.clone())
    }
    fn index(&self) -> Result<&TableIndex> {
        self.index
            .get_or_init(|| {
                let mut records = Vec::new();
                if let Some(entries) = self.root.get_child("CheatEntries") {
                    collect(entries, None, &mut records).map_err(|e| e.to_string())?;
                }
                let mut ids = BTreeMap::new();
                for (i, record) in records.iter().enumerate() {
                    if ids.insert(record.id, i).is_some() {
                        return Err("duplicate CT entry ID".into());
                    }
                }
                Ok(TableIndex { records, ids })
            })
            .as_ref()
            .map_err(invalid)
    }
    pub fn record(&self, id: u32) -> Result<MemoryRecord> {
        let index = self.index()?;
        index
            .ids
            .get(&id)
            .map(|&i| index.records[i].clone())
            .ok_or_else(|| invalid(format!("entry {id} not found")))
    }
    pub fn add(
        &mut self,
        description: &str,
        ty: ValueType,
        address: &str,
        parent: Option<u32>,
    ) -> Result<u32> {
        let id = self
            .records()?
            .iter()
            .map(|r| r.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| invalid("entry ID overflow"))?;
        let root = if let Some(parent) = parent {
            find_mut(&mut self.root, parent).ok_or_else(|| invalid("parent entry not found"))?
        } else {
            &mut self.root
        };
        if root.get_child("CheatEntries").is_none() {
            root.children
                .push(XMLNode::Element(Element::new("CheatEntries")));
        }
        let mut entry = Element::new("CheatEntry");
        put(&mut entry, "ID", id);
        put(&mut entry, "Description", format!("\"{description}\""));
        put_type(&mut entry, ty);
        put(&mut entry, "Address", address);
        root.get_mut_child("CheatEntries")
            .expect("created entries")
            .children
            .push(XMLNode::Element(entry));
        self.index.take();
        Ok(id)
    }
    pub fn set(&mut self, id: u32, field: &str, value: &str) -> Result<()> {
        let entry = find_mut(&mut self.root, id).ok_or_else(|| invalid("entry not found"))?;
        match field {
            "description" => put(entry, "Description", format!("\"{value}\"")),
            "address" => put(entry, "Address", value),
            "script" => {
                put(entry, "VariableType", "Auto Assembler Script");
                put(entry, "AssemblerScript", value);
            }
            "type" => put_type(entry, value.parse()?),
            "length" => {
                let length = value
                    .parse::<usize>()
                    .map_err(|_| invalid("invalid length"))?;
                put(entry, "Length", length);
                put(entry, "ByteLength", length);
            }
            "offsets" => {
                let mut offsets = Element::new("Offsets");
                for offset in value.split(',').filter(|s| !s.trim().is_empty()) {
                    parse_offset(offset.trim())?;
                    let mut node = Element::new("Offset");
                    node.children.push(XMLNode::Text(offset.trim().into()));
                    offsets.children.push(XMLNode::Element(node));
                }
                entry
                    .children
                    .retain(|c| !matches!(c,XMLNode::Element(e) if e.name=="Offsets"));
                entry.children.push(XMLNode::Element(offsets));
            }
            "group" => put(
                entry,
                "GroupHeader",
                if value == "true" || value == "1" {
                    "1"
                } else {
                    "0"
                },
            ),
            _ => {
                return Err(invalid(
                    "editable fields: description, address, type, length, offsets, group, script",
                ));
            }
        }
        self.index.take();
        Ok(())
    }
    pub fn remove(&mut self, id: u32) -> Result<()> {
        fn remove(node: &mut Element, id: u32) -> bool {
            if let Some(index)=node.children.iter().position(|c|matches!(c,XMLNode::Element(e) if e.name=="CheatEntry" && text(e,"ID").and_then(|v|v.parse::<u32>().ok())==Some(id))) {node.children.remove(index);return true;}
            node.children.iter_mut().any(|c| {
                if let XMLNode::Element(e) = c
                    && matches!(e.name.as_str(), "CheatEntries" | "CheatEntry")
                {
                    remove(e, id)
                } else {
                    false
                }
            })
        }
        if remove(&mut self.root, id) {
            self.index.take();
            Ok(())
        } else {
            Err(invalid("entry not found"))
        }
    }
    /// Freeze a stable pre-order selection, including missing explicitly selected
    /// IDs so batch operations can report their individual failures.
    pub fn selected_ids(&self, ids: &[u32], recursive: bool) -> Result<Vec<u32>> {
        let index = self.index()?;
        let requested: BTreeSet<_> = ids.iter().copied().collect();
        let mut selected = BTreeSet::new();
        let mut output = Vec::new();
        for record in &index.records {
            if ids.is_empty()
                || requested.contains(&record.id)
                || recursive && record.parent.is_some_and(|p| selected.contains(&p))
            {
                selected.insert(record.id);
                output.push(record.id);
            }
        }
        output.extend(requested.difference(&selected).copied());
        Ok(output)
    }
    pub fn move_record(
        &mut self,
        id: u32,
        parent: Option<u32>,
        position: Option<usize>,
    ) -> Result<()> {
        self.record(id)?;
        if let Some(parent) = parent {
            self.record(parent)?;
            if self.selected_ids(&[id], true)?.contains(&parent) {
                return Err(invalid("CT move would create a hierarchy cycle"));
            }
        }
        let count = self
            .index()?
            .records
            .iter()
            .filter(|r| r.parent == parent && r.id != id)
            .count();
        if position.is_some_and(|p| p > count) {
            return Err(invalid("CT child position out of range"));
        }
        fn take(node: &mut Element, id: u32) -> Option<Element> {
            if let Some(i) = node.children.iter().position(|n| matches!(n, XMLNode::Element(e) if e.name == "CheatEntry" && text(e,"ID").and_then(|s| s.parse::<u32>().ok()) == Some(id)))
                && let XMLNode::Element(entry) = node.children.remove(i) { return Some(entry); }
            node.children.iter_mut().find_map(|n| match n {
                XMLNode::Element(e) if matches!(e.name.as_str(), "CheatEntries" | "CheatEntry") => {
                    take(e, id)
                }
                _ => None,
            })
        }
        let entry = take(&mut self.root, id).ok_or_else(|| invalid("entry not found"))?;
        let parent = if let Some(parent) = parent {
            find_mut(&mut self.root, parent).expect("validated parent outside subtree")
        } else {
            &mut self.root
        };
        if parent.get_child("CheatEntries").is_none() {
            parent
                .children
                .push(XMLNode::Element(Element::new("CheatEntries")));
        }
        let entries = parent.get_mut_child("CheatEntries").unwrap();
        let position = position.unwrap_or(count);
        let insert = entries
            .children
            .iter()
            .enumerate()
            .filter(|(_, n)| matches!(n, XMLNode::Element(e) if e.name == "CheatEntry"))
            .nth(position)
            .map_or(entries.children.len(), |(i, _)| i);
        entries.children.insert(insert, XMLNode::Element(entry));
        self.index.take();
        Ok(())
    }
}
fn find_mut(node: &mut Element, id: u32) -> Option<&mut Element> {
    if node.name == "CheatEntry" && text(node, "ID").and_then(|v| v.parse::<u32>().ok()) == Some(id)
    {
        return Some(node);
    }
    node.children.iter_mut().find_map(|child| {
        if let XMLNode::Element(e) = child
            && matches!(e.name.as_str(), "CheatEntries" | "CheatEntry")
        {
            find_mut(e, id)
        } else {
            None
        }
    })
}
fn parse_offset(value: &str) -> Result<i64> {
    let (sign, value) = if let Some(v) = value.strip_prefix('-') {
        (-1_i128, v)
    } else {
        (1, value)
    };
    let number = i128::from_str_radix(value.strip_prefix("0x").unwrap_or(value), 16)
        .map_err(|_| invalid("unsupported nonliteral CT offset"))?
        * sign;
    i64::try_from(number).map_err(|_| invalid("CT offset overflow"))
}
fn put_type(entry: &mut Element, ty: ValueType) {
    let name = match ty {
        ValueType::U8 | ValueType::I8 => "Byte",
        ValueType::U16 | ValueType::I16 => "2 Bytes",
        ValueType::U32 | ValueType::I32 => "4 Bytes",
        ValueType::U64 | ValueType::I64 => "8 Bytes",
        ValueType::F32 => "Float",
        ValueType::F64 => "Double",
        ValueType::Utf8 | ValueType::Utf16 => "String",
        ValueType::Bytes => "Array of byte",
    };
    put(entry, "VariableType", name);
    put(
        entry,
        "ShowAsSigned",
        if matches!(
            ty,
            ValueType::I8 | ValueType::I16 | ValueType::I32 | ValueType::I64
        ) {
            1
        } else {
            0
        },
    );
    if matches!(ty, ValueType::Utf8 | ValueType::Utf16) {
        put(entry, "Unicode", if ty == ValueType::Utf16 { 1 } else { 0 });
        put(entry, "Length", 16);
    }
    if ty == ValueType::Bytes {
        put(entry, "ByteLength", 1);
    }
}
fn collect(entries: &Element, parent: Option<u32>, output: &mut Vec<MemoryRecord>) -> Result<()> {
    for child in &entries.children {
        let XMLNode::Element(entry) = child else {
            continue;
        };
        if entry.name != "CheatEntry" {
            continue;
        }
        let id = text(entry, "ID")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("CT entry needs an integer ID"))?;
        let group = text(entry, "GroupHeader").as_deref() == Some("1");
        let signed = text(entry, "ShowAsSigned").as_deref() == Some("1");
        let unicode = text(entry, "Unicode").as_deref() == Some("1");
        let name = text(entry, "VariableType").unwrap_or_default();
        let ty = match name.as_str() {
            "Byte" => Some(if signed { ValueType::I8 } else { ValueType::U8 }),
            "2 Bytes" => Some(if signed {
                ValueType::I16
            } else {
                ValueType::U16
            }),
            "4 Bytes" => Some(if signed {
                ValueType::I32
            } else {
                ValueType::U32
            }),
            "8 Bytes" => Some(if signed {
                ValueType::I64
            } else {
                ValueType::U64
            }),
            "Float" => Some(ValueType::F32),
            "Double" => Some(ValueType::F64),
            "String" => Some(if unicode {
                ValueType::Utf16
            } else {
                ValueType::Utf8
            }),
            "Array of byte" => Some(ValueType::Bytes),
            _ => None,
        };
        let script = text(entry, "AssemblerScript");
        let mut unsupported = None;
        if !group && ty.is_none() && script.is_none() {
            unsupported = Some(format!("unsupported variable type: {name}"));
        }
        // Import preserves script structure. Lua and AA validation belongs to activation;
        // parsing a CT must never execute mixed-script blocks.
        let mut offsets = Vec::new();
        if let Some(nodes) = entry.get_child("Offsets") {
            for node in &nodes.children {
                if let XMLNode::Element(e) = node
                    && e.name == "Offset"
                {
                    match parse_offset(&e.get_text().unwrap_or_default()) {
                        Ok(v) => offsets.push(v),
                        Err(e) => unsupported = Some(e.to_string()),
                    }
                }
            }
        }
        let length = text(
            entry,
            if ty == Some(ValueType::Bytes) {
                "ByteLength"
            } else {
                "Length"
            },
        )
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .saturating_mul(if ty == Some(ValueType::Utf16) { 2 } else { 1 });
        output.push(MemoryRecord {
            id,
            parent,
            description: text(entry, "Description")
                .unwrap_or_default()
                .trim_matches('"')
                .into(),
            address: AddressExpr {
                base: text(entry, "Address").unwrap_or_default(),
                offsets,
            },
            value_type: ty,
            length,
            group,
            script,
            unsupported,
        });
        if let Some(children) = entry.get_child("CheatEntries") {
            collect(children, Some(id), output)?;
        }
    }
    Ok(())
}

/// Accepts CE enable/disable wrappers only when every executable section is Lua.
pub fn lua_sections(source: &str) -> Result<(String, String)> {
    let mut enable = String::new();
    let mut disable = String::new();
    let mut section = 0;
    let mut lua = false;
    for line in source.lines() {
        match line.trim().to_ascii_lowercase().as_str() {
            "[enable]" => {
                section = 1;
                continue;
            }
            "[disable]" => {
                section = 2;
                continue;
            }
            "{$lua}" => {
                lua = true;
                continue;
            }
            "{$asm}" => {
                lua = false;
                continue;
            }
            _ => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        if !lua {
            if line.trim_start().starts_with("//") {
                continue;
            }
            return Err(crate::Error::Unsupported(
                "Auto Assembler instructions".into(),
            ));
        }
        if section == 0 {
            enable.push_str(line);
            enable.push('\n');
            disable.push_str(line);
            disable.push('\n');
        } else {
            let output = if section == 1 {
                &mut enable
            } else {
                &mut disable
            };
            output.push_str(line);
            output.push('\n');
        }
    }
    Ok((enable, disable))
}
