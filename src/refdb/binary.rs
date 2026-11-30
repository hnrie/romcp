use std::collections::HashMap;

use crate::error::{AppError, AppResult};
use crate::refdb::types::{
    RefCallbackInfo, RefClassInfo, RefDbStats, RefEnumInfo, RefEnumItemInfo, RefEventInfo,
    RefFunctionInfo, RefParameter, RefPropertyInfo, RefTypeInfo, RefTypeRef, class_ref_url,
    enum_item_ref_url, enum_ref_url, member_ref_url, sanitize_ref_entity_name, type_ref_url,
};

const ROW_SIZE: usize = 23;
const U8_SENTINEL: u8 = 0xFF;
const U16_SENTINEL: u16 = 0xFFFF;
const U32_SENTINEL: u32 = 0xFFFF_FFFF;
const NIBBLE_SENTINEL: u8 = 0x0F;

/// In-memory parsed representation of `https://robloxapi.github.io/ref/search.db`
/// with lowercase lookup indices for fast queries.
#[derive(Debug, Clone)]
pub struct ParsedRefDb {
    pub classes: Vec<RefClassInfo>,
    pub class_index: HashMap<String, usize>,

    pub properties: Vec<RefPropertyInfo>,
    pub props_by_class: HashMap<String, Vec<usize>>,

    pub functions: Vec<RefFunctionInfo>,
    pub funcs_by_class: HashMap<String, Vec<usize>>,

    pub events: Vec<RefEventInfo>,
    pub events_by_class: HashMap<String, Vec<usize>>,

    pub callbacks: Vec<RefCallbackInfo>,
    pub callbacks_by_class: HashMap<String, Vec<usize>>,

    pub enums: Vec<RefEnumInfo>,
    pub enum_index: HashMap<String, usize>,

    pub enum_items: Vec<RefEnumItemInfo>,
    pub items_by_enum: HashMap<String, Vec<usize>>,

    pub types: Vec<RefTypeInfo>,
    pub type_index: HashMap<String, usize>,

    pub known_tags: Vec<String>,
    pub known_secs: Vec<String>,
    pub known_safes: Vec<String>,
    pub known_cats: Vec<String>,
}

impl ParsedRefDb {
    /// Parses the little-endian binary `/ref/search.db` format into structured tables and indices.
    pub fn parse(bytes: &[u8]) -> AppResult<Self> {
        let mut cursor = ByteCursor::new(bytes);

        let len_strings = cursor.read_u16("len_strings")? as usize;
        let len_blob = cursor.read_u24("len_blob")? as usize;
        let len_types = cursor.read_u8("len_types")? as usize;
        let len_tags = cursor.read_u8("len_tags")? as usize;
        let len_secs = cursor.read_u8("len_secs")? as usize;
        let len_safes = cursor.read_u8("len_safes")? as usize;
        let len_cats = cursor.read_u8("len_cats")? as usize;

        let mut table_lengths = Vec::with_capacity(len_types);
        for _ in 0..len_types {
            table_lengths.push(cursor.read_u16("table_length")? as usize);
        }

        let string_lengths = cursor.read_slice(len_strings, "string_lengths")?;
        let string_blob = cursor.read_slice(len_blob, "string_blob")?;

        let mut strings = Vec::with_capacity(len_strings);
        let mut blob_pos = 0usize;
        for (idx, &slen) in string_lengths.iter().enumerate() {
            let slen = slen as usize;
            let end = blob_pos.checked_add(slen).ok_or_else(|| {
                AppError::parse("search.db", format!("string blob overflow at string {idx}"))
            })?;
            if end > string_blob.len() {
                return Err(AppError::parse(
                    "search.db",
                    format!(
                        "string {idx} length {slen} exceeds string_blob size {}",
                        string_blob.len()
                    ),
                ));
            }
            let s = std::str::from_utf8(&string_blob[blob_pos..end]).map_err(|e| {
                AppError::parse("search.db", format!("invalid UTF-8 at string {idx}: {e}"))
            })?;
            strings.push(s.to_owned());
            blob_pos = end;
        }

        let type_ids = cursor.read_slice(len_types, "type_ids")?;
        let tag_ids = cursor.read_slice(len_tags, "tag_ids")?;
        let sec_ids = cursor.read_slice(len_secs, "sec_ids")?;
        let safe_ids = cursor.read_slice(len_safes, "safe_ids")?;
        let cat_ids = cursor.read_slice(len_cats, "cat_ids")?;

        let table_names = resolve_id_list(type_ids, &strings, "type_ids")?;
        let raw_tags = resolve_id_list(tag_ids, &strings, "tag_ids")?;
        let raw_secs = resolve_id_list(sec_ids, &strings, "sec_ids")?;
        let raw_safes = resolve_id_list(safe_ids, &strings, "safe_ids")?;
        let raw_cats = resolve_id_list(cat_ids, &strings, "cat_ids")?;

        let total_rows: usize = table_lengths
            .iter()
            .try_fold(0usize, |acc, &n| acc.checked_add(n))
            .ok_or_else(|| AppError::parse("search.db", "table row count overflow"))?;
        let expected_row_bytes = total_rows
            .checked_mul(ROW_SIZE)
            .ok_or_else(|| AppError::parse("search.db", "row byte size overflow"))?;

        if cursor.remaining() < expected_row_bytes {
            return Err(AppError::parse(
                "search.db",
                format!(
                    "truncated row section: expected at least {expected_row_bytes} bytes for {total_rows} rows, found {}",
                    cursor.remaining()
                ),
            ));
        }

        let mut classes = Vec::new();
        let mut class_index = HashMap::new();

        let mut properties = Vec::new();
        let mut props_by_class: HashMap<String, Vec<usize>> = HashMap::new();

        let mut functions = Vec::new();
        let mut funcs_by_class: HashMap<String, Vec<usize>> = HashMap::new();

        let mut events = Vec::new();
        let mut events_by_class: HashMap<String, Vec<usize>> = HashMap::new();

        let mut callbacks = Vec::new();
        let mut callbacks_by_class: HashMap<String, Vec<usize>> = HashMap::new();

        let mut enums = Vec::new();
        let mut enum_index = HashMap::new();

        let mut enum_items = Vec::new();
        let mut items_by_enum: HashMap<String, Vec<usize>> = HashMap::new();

        let mut types = Vec::new();
        let mut type_index = HashMap::new();

        for (table_name, &row_count) in table_names.iter().zip(table_lengths.iter()) {
            let table_bytes = cursor.read_slice(row_count * ROW_SIZE, table_name)?;
            let rows: Vec<&[u8]> = table_bytes
                .as_chunks::<ROW_SIZE>()
                .0
                .iter()
                .map(|chunk| chunk.as_slice())
                .collect();

            match table_name.as_str() {
                "Class" => {
                    parse_classes(&rows, &strings, &raw_tags, &mut classes, &mut class_index)?;
                }
                "Property" => {
                    parse_properties(
                        &rows,
                        &strings,
                        &raw_tags,
                        &raw_secs,
                        &raw_safes,
                        &raw_cats,
                        &mut properties,
                        &mut props_by_class,
                    )?;
                }
                "Function" => {
                    parse_functions(
                        &rows,
                        &strings,
                        &raw_tags,
                        &raw_secs,
                        &raw_safes,
                        &raw_cats,
                        &mut functions,
                        &mut funcs_by_class,
                    )?;
                }
                "Event" => {
                    parse_events(
                        &rows,
                        &strings,
                        &raw_tags,
                        &raw_secs,
                        &raw_safes,
                        &raw_cats,
                        &mut events,
                        &mut events_by_class,
                    )?;
                }
                "Callback" => {
                    parse_callbacks(
                        &rows,
                        &strings,
                        &raw_tags,
                        &raw_secs,
                        &raw_safes,
                        &raw_cats,
                        &mut callbacks,
                        &mut callbacks_by_class,
                    )?;
                }
                "Enum" => {
                    parse_enums(&rows, &strings, &raw_tags, &mut enums, &mut enum_index)?;
                }
                "EnumItem" => {
                    parse_enum_items(
                        &rows,
                        &strings,
                        &raw_tags,
                        &mut enum_items,
                        &mut items_by_enum,
                    )?;
                }
                "Type" => {
                    parse_types(
                        &rows,
                        &strings,
                        &raw_tags,
                        &raw_cats,
                        &mut types,
                        &mut type_index,
                    )?;
                }
                _ => {
                    // Unknown future table kind: skip cleanly without failing.
                }
            }
        }

        let known_tags = raw_tags.into_iter().filter(|s| !s.is_empty()).collect();
        let known_secs = raw_secs.into_iter().filter(|s| !s.is_empty()).collect();
        let known_safes = raw_safes.into_iter().filter(|s| !s.is_empty()).collect();
        let known_cats = raw_cats.into_iter().filter(|s| !s.is_empty()).collect();

        Ok(Self {
            classes,
            class_index,
            properties,
            props_by_class,
            functions,
            funcs_by_class,
            events,
            events_by_class,
            callbacks,
            callbacks_by_class,
            enums,
            enum_index,
            enum_items,
            items_by_enum,
            types,
            type_index,
            known_tags,
            known_secs,
            known_safes,
            known_cats,
        })
    }

    pub fn stats(&self) -> RefDbStats {
        let classes_removed = self.classes.iter().filter(|c| c.removed).count();
        let classes_present = self.classes.len() - classes_removed;
        let enums_removed = self.enums.iter().filter(|e| e.removed).count();
        let enums_present = self.enums.len() - enums_removed;

        RefDbStats {
            classes_present,
            classes_removed,
            properties: self.properties.len(),
            functions: self.functions.len(),
            events: self.events.len(),
            callbacks: self.callbacks.len(),
            enums_present,
            enums_removed,
            enum_items: self.enum_items.len(),
            types: self.types.len(),
            known_tags: self.known_tags.clone(),
            known_security_levels: self.known_secs.clone(),
            known_thread_safety_levels: self.known_safes.clone(),
            known_value_categories: self.known_cats.clone(),
        }
    }
}

struct ByteCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize, label: &str) -> AppResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| AppError::parse("search.db", format!("offset overflow reading {label}")))?;
        if end > self.bytes.len() {
            return Err(AppError::parse(
                "search.db",
                format!(
                    "unexpected EOF reading {label}: need {len} bytes at offset {}, total {}",
                    self.pos,
                    self.bytes.len()
                ),
            ));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self, label: &str) -> AppResult<u8> {
        Ok(self.read_slice(1, label)?[0])
    }

    fn read_u16(&mut self, label: &str) -> AppResult<u16> {
        let s = self.read_slice(2, label)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn read_u24(&mut self, label: &str) -> AppResult<u32> {
        let s = self.read_slice(3, label)?;
        let lo = u16::from_le_bytes([s[0], s[1]]) as u32;
        let hi = (s[2] as u32) << 16;
        Ok(lo | hi)
    }
}

fn resolve_id_list(ids: &[u8], strings: &[String], label: &str) -> AppResult<Vec<String>> {
    let mut out = Vec::with_capacity(ids.len());
    for (pos, &id) in ids.iter().enumerate() {
        let s = strings.get(id as usize).ok_or_else(|| {
            AppError::parse(
                "search.db",
                format!("{label}[{pos}] references out-of-bounds string index {id}"),
            )
        })?;
        out.push(s.clone());
    }
    Ok(out)
}

#[inline]
fn row_u16(row: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([row[offset], row[offset + 1]])
}

#[inline]
fn row_u32(row: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        row[offset],
        row[offset + 1],
        row[offset + 2],
        row[offset + 3],
    ])
}

#[inline]
fn is_continuation(row: &[u8]) -> bool {
    row_u32(row, 4) == U32_SENTINEL
}

#[inline]
fn decode_bool(byte: u8) -> bool {
    byte != 0 && byte != U8_SENTINEL
}

fn decode_str_opt(idx: u16, strings: &[String], label: &str) -> AppResult<Option<String>> {
    if idx == U16_SENTINEL {
        return Ok(None);
    }
    let s = strings.get(idx as usize).ok_or_else(|| {
        AppError::parse(
            "search.db",
            format!("{label} references out-of-bounds string index {idx}"),
        )
    })?;
    if s.is_empty() {
        Ok(None)
    } else {
        Ok(Some(s.clone()))
    }
}

fn decode_str_required(idx: u16, strings: &[String], label: &str) -> AppResult<String> {
    if idx == U16_SENTINEL {
        return Err(AppError::parse(
            "search.db",
            format!("{label} is missing (sentinel 0xFFFF)"),
        ));
    }
    strings.get(idx as usize).cloned().ok_or_else(|| {
        AppError::parse(
            "search.db",
            format!("{label} references out-of-bounds string index {idx}"),
        )
    })
}

fn decode_nibble(table: &[String], nibble: u8) -> Option<String> {
    if nibble == NIBBLE_SENTINEL {
        return None;
    }
    let s = table.get(nibble as usize)?;
    if s.is_empty() {
        None
    } else {
        Some(s.clone())
    }
}

fn decode_flags(flags: u32, raw_tags: &[String]) -> (bool, Vec<String>) {
    let removed = (flags & 1) != 0;
    let mut tags = Vec::new();
    for (i, tag) in raw_tags.iter().enumerate() {
        if i >= 31 {
            break;
        }
        if (flags & (1u32 << (i + 1))) != 0 && !tag.is_empty() {
            tags.push(tag.clone());
        }
    }
    (removed, tags)
}

fn parse_classes(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    out: &mut Vec<RefClassInfo>,
    index: &mut HashMap<String, usize>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let name = decode_str_required(row_u16(row, 0), strings, "Class.PRIMARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let member_count = row_u16(row, 11);
        let memory_category = decode_str_opt(row_u16(row, 19), strings, "Class.MEM_CAT")?;

        let mut indexed_supers: Vec<(u8, String)> = Vec::new();
        let mut subclasses: Vec<String> = Vec::new();

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            let sub = rows[i];
            let sup_idx = row_u16(sub, 15);
            if sup_idx != U16_SENTINEL
                && let Some(sup_name) = decode_str_opt(sup_idx, strings, "Class.SUPERCLASS")?
            {
                let anc = sub[13];
                indexed_supers.push((anc, sup_name));
            }
            let sub_idx = row_u16(sub, 17);
            if sub_idx != U16_SENTINEL
                && let Some(sub_name) = decode_str_opt(sub_idx, strings, "Class.SUBCLASS")?
            {
                subclasses.push(sub_name);
            }
            i += 1;
        }

        indexed_supers.sort_by_key(|(anc, _)| *anc);
        let superclasses = indexed_supers.into_iter().map(|(_, s)| s).collect();

        let ref_url = class_ref_url(&name);
        let docs_url = format!(
            "https://create.roblox.com/docs/reference/engine/classes/{}",
            sanitize_ref_entity_name(&name)
        );

        let key = name.to_ascii_lowercase();
        let entry_idx = out.len();
        let should_insert = match index.get(&key) {
            None => true,
            Some(&existing_idx) => out[existing_idx].removed && !removed,
        };
        if should_insert {
            index.insert(key, entry_idx);
        }

        out.push(RefClassInfo {
            name,
            removed,
            tags,
            memory_category,
            superclasses,
            subclasses,
            member_count,
            ref_url,
            docs_url,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_properties(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    raw_secs: &[String],
    raw_safes: &[String],
    raw_cats: &[String],
    out: &mut Vec<RefPropertyInfo>,
    by_class: &mut HashMap<String, Vec<usize>>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let class_name = decode_str_required(row_u16(row, 0), strings, "Property.PRIMARY")?;
        let name = decode_str_required(row_u16(row, 2), strings, "Property.SECONDARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let can_save = decode_bool(row[11]);
        let can_load = decode_bool(row[12]);

        let thread_safety = decode_nibble(raw_safes, row[13] & 0x0F);
        let read_security = decode_nibble(raw_secs, row[13] >> 4);
        let write_security = decode_nibble(raw_secs, row[14] & 0x0F);
        let value_type_cat = decode_nibble(raw_cats, row[14] >> 4);
        let value_type_name =
            decode_str_opt(row_u16(row, 15), strings, "Property.VALUE_TYPE_NAME")?
                .unwrap_or_default();
        let category = decode_str_opt(row_u16(row, 19), strings, "Property.CATEGORY")?;
        let default = decode_str_opt(row_u16(row, 21), strings, "Property.DEFAULT")?;

        let ref_url = member_ref_url(&class_name, &name);
        let class_key = class_name.to_ascii_lowercase();
        let entry_idx = out.len();
        by_class.entry(class_key).or_default().push(entry_idx);

        out.push(RefPropertyInfo {
            class_name,
            name,
            removed,
            tags,
            value_type: RefTypeRef {
                name: value_type_name,
                category: value_type_cat,
                optional: false,
            },
            category,
            default,
            can_save,
            can_load,
            read_security,
            write_security,
            thread_safety,
            ref_url,
        });

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            i += 1;
        }
    }
    Ok(())
}

fn parse_return_and_param_subrow(
    sub: &[u8],
    strings: &[String],
    raw_cats: &[String],
    returns: &mut Vec<RefTypeRef>,
    parameters: &mut Vec<RefParameter>,
    allow_returns: bool,
) -> AppResult<()> {
    if allow_returns {
        let ret_name_idx = row_u16(sub, 15);
        if ret_name_idx != U16_SENTINEL {
            let name = decode_str_required(ret_name_idx, strings, "RETURN_TYPE_NAME")?;
            let category = decode_nibble(raw_cats, sub[14] >> 4);
            let optional = decode_bool(sub[12]);
            returns.push(RefTypeRef {
                name,
                category,
                optional,
            });
        }
    }

    let param_type_idx = row_u16(sub, 17);
    let param_name_idx = row_u16(sub, 19);
    if param_name_idx != U16_SENTINEL || param_type_idx != U16_SENTINEL {
        let param_name = decode_str_opt(param_name_idx, strings, "PARAM_NAME")?.unwrap_or_default();
        let type_name =
            decode_str_opt(param_type_idx, strings, "PARAM_TYPE_NAME")?.unwrap_or_default();
        let category = decode_nibble(raw_cats, sub[14] & 0x0F);
        let optional = decode_bool(sub[11]);
        let default = decode_str_opt(row_u16(sub, 21), strings, "PARAM_DEFAULT")?;
        parameters.push(RefParameter {
            name: param_name,
            value_type: RefTypeRef {
                name: type_name,
                category,
                optional,
            },
            default,
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_functions(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    raw_secs: &[String],
    raw_safes: &[String],
    raw_cats: &[String],
    out: &mut Vec<RefFunctionInfo>,
    by_class: &mut HashMap<String, Vec<usize>>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let class_name = decode_str_required(row_u16(row, 0), strings, "Function.PRIMARY")?;
        let name = decode_str_required(row_u16(row, 2), strings, "Function.SECONDARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let thread_safety = decode_nibble(raw_safes, row[13] & 0x0F);
        let security = decode_nibble(raw_secs, row[13] >> 4);

        let mut returns = Vec::new();
        let mut parameters = Vec::new();

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            parse_return_and_param_subrow(
                rows[i],
                strings,
                raw_cats,
                &mut returns,
                &mut parameters,
                true,
            )?;
            i += 1;
        }

        let ref_url = member_ref_url(&class_name, &name);
        let class_key = class_name.to_ascii_lowercase();
        let entry_idx = out.len();
        by_class.entry(class_key).or_default().push(entry_idx);

        out.push(RefFunctionInfo {
            class_name,
            name,
            removed,
            tags,
            parameters,
            returns,
            security,
            thread_safety,
            ref_url,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_events(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    raw_secs: &[String],
    raw_safes: &[String],
    raw_cats: &[String],
    out: &mut Vec<RefEventInfo>,
    by_class: &mut HashMap<String, Vec<usize>>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let class_name = decode_str_required(row_u16(row, 0), strings, "Event.PRIMARY")?;
        let name = decode_str_required(row_u16(row, 2), strings, "Event.SECONDARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let thread_safety = decode_nibble(raw_safes, row[13] & 0x0F);
        let security = decode_nibble(raw_secs, row[13] >> 4);

        let mut unused_returns = Vec::new();
        let mut parameters = Vec::new();

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            parse_return_and_param_subrow(
                rows[i],
                strings,
                raw_cats,
                &mut unused_returns,
                &mut parameters,
                false,
            )?;
            i += 1;
        }

        let ref_url = member_ref_url(&class_name, &name);
        let class_key = class_name.to_ascii_lowercase();
        let entry_idx = out.len();
        by_class.entry(class_key).or_default().push(entry_idx);

        out.push(RefEventInfo {
            class_name,
            name,
            removed,
            tags,
            parameters,
            security,
            thread_safety,
            ref_url,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_callbacks(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    raw_secs: &[String],
    raw_safes: &[String],
    raw_cats: &[String],
    out: &mut Vec<RefCallbackInfo>,
    by_class: &mut HashMap<String, Vec<usize>>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let class_name = decode_str_required(row_u16(row, 0), strings, "Callback.PRIMARY")?;
        let name = decode_str_required(row_u16(row, 2), strings, "Callback.SECONDARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let thread_safety = decode_nibble(raw_safes, row[13] & 0x0F);
        let security = decode_nibble(raw_secs, row[13] >> 4);

        let mut returns = Vec::new();
        let mut parameters = Vec::new();

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            parse_return_and_param_subrow(
                rows[i],
                strings,
                raw_cats,
                &mut returns,
                &mut parameters,
                true,
            )?;
            i += 1;
        }

        let ref_url = member_ref_url(&class_name, &name);
        let class_key = class_name.to_ascii_lowercase();
        let entry_idx = out.len();
        by_class.entry(class_key).or_default().push(entry_idx);

        out.push(RefCallbackInfo {
            class_name,
            name,
            removed,
            tags,
            parameters,
            returns,
            security,
            thread_safety,
            ref_url,
        });
    }
    Ok(())
}

fn parse_enums(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    out: &mut Vec<RefEnumInfo>,
    index: &mut HashMap<String, usize>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let name = decode_str_required(row_u16(row, 0), strings, "Enum.PRIMARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let item_count = row_u16(row, 9);

        let ref_url = enum_ref_url(&name);
        let docs_url = format!(
            "https://create.roblox.com/docs/reference/engine/enums/{}",
            sanitize_ref_entity_name(&name)
        );

        let key = name.to_ascii_lowercase();
        let entry_idx = out.len();
        let should_insert = match index.get(&key) {
            None => true,
            Some(&existing_idx) => out[existing_idx].removed && !removed,
        };
        if should_insert {
            index.insert(key, entry_idx);
        }

        out.push(RefEnumInfo {
            name,
            removed,
            tags,
            item_count,
            ref_url,
            docs_url,
        });

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            i += 1;
        }
    }
    Ok(())
}

fn parse_enum_items(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    out: &mut Vec<RefEnumItemInfo>,
    by_enum: &mut HashMap<String, Vec<usize>>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let enum_name = decode_str_required(row_u16(row, 0), strings, "EnumItem.PRIMARY")?;
        let name = decode_str_required(row_u16(row, 2), strings, "EnumItem.SECONDARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let value = row_u32(row, 9);

        let mut legacy_names = Vec::new();
        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            let sub = rows[i];
            let leg_idx = row_u16(sub, 15);
            if leg_idx != U16_SENTINEL
                && let Some(leg_name) = decode_str_opt(leg_idx, strings, "EnumItem.LEGACY_NAME")?
            {
                legacy_names.push(leg_name);
            }
            i += 1;
        }

        let ref_url = enum_item_ref_url(&enum_name, &name);
        let enum_key = enum_name.to_ascii_lowercase();
        let entry_idx = out.len();
        by_enum.entry(enum_key).or_default().push(entry_idx);

        out.push(RefEnumItemInfo {
            enum_name,
            name,
            value,
            removed,
            tags,
            legacy_names,
            ref_url,
        });
    }
    Ok(())
}

fn parse_types(
    rows: &[&[u8]],
    strings: &[String],
    raw_tags: &[String],
    raw_cats: &[String],
    out: &mut Vec<RefTypeInfo>,
    index: &mut HashMap<String, usize>,
) -> AppResult<()> {
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if is_continuation(row) {
            i += 1;
            continue;
        }

        let name = decode_str_required(row_u16(row, 0), strings, "Type.PRIMARY")?;
        let (removed, tags) = decode_flags(row_u32(row, 4), raw_tags);
        let category = decode_nibble(raw_cats, row[14] & 0x0F);

        let ref_url = type_ref_url(&name);
        let docs_url = format!(
            "https://create.roblox.com/docs/reference/engine/datatypes/{}",
            sanitize_ref_entity_name(&name)
        );

        let key = name.to_ascii_lowercase();
        let entry_idx = out.len();
        let should_insert = match index.get(&key) {
            None => true,
            Some(&existing_idx) => out[existing_idx].removed && !removed,
        };
        if should_insert {
            index.insert(key, entry_idx);
        }

        out.push(RefTypeInfo {
            name,
            category,
            removed,
            tags,
            ref_url,
            docs_url,
        });

        i += 1;
        while i < rows.len() && is_continuation(rows[i]) {
            i += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SyntheticDbBuilder {
        strings: Vec<String>,
        str_map: HashMap<String, u16>,
        types: Vec<u8>,
        tags: Vec<u8>,
        secs: Vec<u8>,
        safes: Vec<u8>,
        cats: Vec<u8>,
        tables: Vec<Vec<[u8; ROW_SIZE]>>,
    }

    impl SyntheticDbBuilder {
        fn new() -> Self {
            Self {
                strings: Vec::new(),
                str_map: HashMap::new(),
                types: Vec::new(),
                tags: Vec::new(),
                secs: Vec::new(),
                safes: Vec::new(),
                cats: Vec::new(),
                tables: Vec::new(),
            }
        }

        fn intern(&mut self, s: &str) -> u16 {
            if let Some(&idx) = self.str_map.get(s) {
                return idx;
            }
            let idx = self.strings.len() as u16;
            self.strings.push(s.to_owned());
            self.str_map.insert(s.to_owned(), idx);
            idx
        }

        fn add_type(&mut self, name: &str) -> usize {
            let sid = self.intern(name) as u8;
            self.types.push(sid);
            self.tables.push(Vec::new());
            self.tables.len() - 1
        }

        fn add_tag(&mut self, name: &str) -> u8 {
            let sid = self.intern(name) as u8;
            self.tags.push(sid);
            (self.tags.len() - 1) as u8
        }

        fn add_sec(&mut self, name: &str) -> u8 {
            let sid = self.intern(name) as u8;
            self.secs.push(sid);
            (self.secs.len() - 1) as u8
        }

        fn add_safe(&mut self, name: &str) -> u8 {
            let sid = self.intern(name) as u8;
            self.safes.push(sid);
            (self.safes.len() - 1) as u8
        }

        fn add_cat(&mut self, name: &str) -> u8 {
            let sid = self.intern(name) as u8;
            self.cats.push(sid);
            (self.cats.len() - 1) as u8
        }

        fn push_row(&mut self, table_idx: usize, row: [u8; ROW_SIZE]) {
            self.tables[table_idx].push(row);
        }

        fn build(&self) -> Vec<u8> {
            let mut blob = Vec::new();
            let mut string_lengths = Vec::with_capacity(self.strings.len());
            for s in &self.strings {
                let b = s.as_bytes();
                string_lengths.push(b.len() as u8);
                blob.extend_from_slice(b);
            }

            let mut buf = Vec::new();
            buf.extend_from_slice(&(self.strings.len() as u16).to_le_bytes());
            let blob_len = blob.len() as u32;
            buf.extend_from_slice(&(blob_len as u16).to_le_bytes());
            buf.push((blob_len >> 16) as u8);
            buf.push(self.types.len() as u8);
            buf.push(self.tags.len() as u8);
            buf.push(self.secs.len() as u8);
            buf.push(self.safes.len() as u8);
            buf.push(self.cats.len() as u8);

            for t in &self.tables {
                buf.extend_from_slice(&(t.len() as u16).to_le_bytes());
            }
            buf.extend_from_slice(&string_lengths);
            buf.extend_from_slice(&blob);
            buf.extend_from_slice(&self.types);
            buf.extend_from_slice(&self.tags);
            buf.extend_from_slice(&self.secs);
            buf.extend_from_slice(&self.safes);
            buf.extend_from_slice(&self.cats);

            for t in &self.tables {
                for row in t {
                    buf.extend_from_slice(row);
                }
            }
            buf
        }
    }

    fn blank_row() -> [u8; ROW_SIZE] {
        [0xFF; ROW_SIZE]
    }

    fn set_u16(row: &mut [u8; ROW_SIZE], offset: usize, val: u16) {
        let b = val.to_le_bytes();
        row[offset] = b[0];
        row[offset + 1] = b[1];
    }

    fn set_u32(row: &mut [u8; ROW_SIZE], offset: usize, val: u32) {
        let b = val.to_le_bytes();
        row[offset..offset + 4].copy_from_slice(&b);
    }

    #[test]
    fn round_trips_all_entity_kinds_and_subrows() {
        let mut b = SyntheticDbBuilder::new();

        // Register metadata strings first so their u8 string indices stay < 256.
        let t_class = b.add_type("Class");
        let t_prop = b.add_type("Property");
        let t_func = b.add_type("Function");
        let t_event = b.add_type("Event");
        let t_cb = b.add_type("Callback");
        let t_enum = b.add_type("Enum");
        let t_enum_item = b.add_type("EnumItem");
        let t_type = b.add_type("Type");

        let tag_dep = b.add_tag("Deprecated");
        let tag_svc = b.add_tag("Service");
        let tag_norep = b.add_tag("NotReplicated");

        let sec_none = b.add_sec("");
        let sec_plugin = b.add_sec("PluginSecurity");
        let sec_roblox = b.add_sec("RobloxScriptSecurity");

        let safe_none = b.add_safe("");
        let safe_read = b.add_safe("ReadSafe");
        let safe_unsafe = b.add_safe("Unsafe");

        let cat_enum = b.add_cat("Enum");
        let cat_prim = b.add_cat("Primitive");
        let cat_dt = b.add_cat("DataType");

        // Intern entity strings.
        let s_part = b.intern("Part");
        let s_basepart = b.intern("BasePart");
        let s_instance = b.intern("Instance");
        let s_seat = b.intern("Seat");
        let s_baseparts_mem = b.intern("BaseParts");
        let s_old_class = b.intern("OldClass");

        let s_shape = b.intern("Shape");
        let s_part_type = b.intern("PartType");
        let s_cat_part = b.intern("Part");
        let s_block = b.intern("Block");

        let s_find = b.intern("FindFirstChild");
        let s_name_param = b.intern("name");
        let s_rec_param = b.intern("recursive");
        let s_string = b.intern("string");
        let s_bool = b.intern("bool");
        let s_false = b.intern("false");

        let s_touched = b.intern("Touched");
        let s_other_part = b.intern("otherPart");

        let s_on_invoke = b.intern("OnInvoke");
        let s_arg = b.intern("arg");
        let s_int = b.intern("int");

        let s_tshirt = b.intern("TShirt");
        let s_teeshirt = b.intern("TeeShirt");
        let s_shirt_old = b.intern("ShirtOld");
        let s_acc_type = b.intern("AccessoryType");

        let s_vec3 = b.intern("Vector3");

        // Class: Part (2 superclasses intentionally out of order to verify ancestor sorting, 1 subclass)
        let mut r = blank_row();
        set_u16(&mut r, 0, s_part);
        set_u32(&mut r, 4, 1u32 << (tag_svc + 1)); // Service tag, not removed
        r[8] = 2; // superclasses
        set_u16(&mut r, 9, 1); // subclasses
        set_u16(&mut r, 11, 4); // members
        set_u16(&mut r, 19, s_baseparts_mem);
        b.push_row(t_class, r);

        // Superclass anc=1 (Instance) before anc=0 (BasePart)
        let mut sub1 = blank_row();
        set_u32(&mut sub1, 4, U32_SENTINEL);
        sub1[13] = 1;
        set_u16(&mut sub1, 15, s_instance);
        b.push_row(t_class, sub1);

        let mut sub0 = blank_row();
        set_u32(&mut sub0, 4, U32_SENTINEL);
        sub0[13] = 0;
        set_u16(&mut sub0, 15, s_basepart);
        b.push_row(t_class, sub0);

        // Subclass Seat
        let mut sub_child = blank_row();
        set_u32(&mut sub_child, 4, U32_SENTINEL);
        set_u16(&mut sub_child, 17, s_seat);
        b.push_row(t_class, sub_child);

        // Removed class
        let mut r_rem = blank_row();
        set_u16(&mut r_rem, 0, s_old_class);
        set_u32(&mut r_rem, 4, 1u32 | (1u32 << (tag_dep + 1)));
        r_rem[8] = 0;
        set_u16(&mut r_rem, 9, 0);
        set_u16(&mut r_rem, 11, 0);
        b.push_row(t_class, r_rem);

        // Property: Part.Shape
        let mut rp = blank_row();
        set_u16(&mut rp, 0, s_part);
        set_u16(&mut rp, 2, s_shape);
        set_u32(&mut rp, 4, 1u32 << (tag_norep + 1));
        rp[11] = 0; // can_save = false
        rp[12] = 1; // can_load = true
        rp[13] = safe_read | (sec_plugin << 4);
        rp[14] = sec_roblox | (cat_enum << 4);
        set_u16(&mut rp, 15, s_part_type);
        set_u16(&mut rp, 19, s_cat_part);
        set_u16(&mut rp, 21, s_block);
        b.push_row(t_prop, rp);

        // Function: Part.FindFirstChild(name: string, recursive: bool? = false) -> Instance?
        let mut rf = blank_row();
        set_u16(&mut rf, 0, s_part);
        set_u16(&mut rf, 2, s_find);
        set_u32(&mut rf, 4, 0);
        rf[8] = 1;
        set_u16(&mut rf, 9, 2);
        rf[13] = safe_read | (sec_none << 4);
        b.push_row(t_func, rf);

        // Return sub-row (optional = true)
        let mut rf_ret = blank_row();
        set_u32(&mut rf_ret, 4, U32_SENTINEL);
        rf_ret[12] = 1; // return_opt = true
        rf_ret[14] = NIBBLE_SENTINEL | (cat_dt << 4);
        set_u16(&mut rf_ret, 15, s_instance);
        b.push_row(t_func, rf_ret);

        // Param 1: name: string
        let mut rf_p1 = blank_row();
        set_u32(&mut rf_p1, 4, U32_SENTINEL);
        rf_p1[11] = 0; // param_opt = false
        rf_p1[14] = cat_prim | (NIBBLE_SENTINEL << 4);
        set_u16(&mut rf_p1, 17, s_string);
        set_u16(&mut rf_p1, 19, s_name_param);
        b.push_row(t_func, rf_p1);

        // Param 2: recursive: bool? = false
        let mut rf_p2 = blank_row();
        set_u32(&mut rf_p2, 4, U32_SENTINEL);
        rf_p2[11] = 1; // param_opt = true
        rf_p2[14] = cat_prim | (NIBBLE_SENTINEL << 4);
        set_u16(&mut rf_p2, 17, s_bool);
        set_u16(&mut rf_p2, 19, s_rec_param);
        set_u16(&mut rf_p2, 21, s_false);
        b.push_row(t_func, rf_p2);

        // Event: Part.Touched(otherPart: BasePart)
        let mut re = blank_row();
        set_u16(&mut re, 0, s_part);
        set_u16(&mut re, 2, s_touched);
        set_u32(&mut re, 4, 0);
        set_u16(&mut re, 9, 1);
        re[13] = safe_unsafe | (sec_none << 4);
        b.push_row(t_event, re);

        let mut re_p = blank_row();
        set_u32(&mut re_p, 4, U32_SENTINEL);
        re_p[11] = 0;
        re_p[14] = cat_dt | (NIBBLE_SENTINEL << 4);
        set_u16(&mut re_p, 17, s_basepart);
        set_u16(&mut re_p, 19, s_other_part);
        b.push_row(t_event, re_p);

        // Callback: Part.OnInvoke(arg: int) -> bool
        let mut rc = blank_row();
        set_u16(&mut rc, 0, s_part);
        set_u16(&mut rc, 2, s_on_invoke);
        set_u32(&mut rc, 4, 0);
        rc[8] = 1;
        set_u16(&mut rc, 9, 1);
        rc[13] = safe_none | (sec_none << 4);
        b.push_row(t_cb, rc);

        let mut rc_sub = blank_row();
        set_u32(&mut rc_sub, 4, U32_SENTINEL);
        rc_sub[11] = 0;
        rc_sub[12] = 0;
        rc_sub[14] = cat_prim | (cat_prim << 4);
        set_u16(&mut rc_sub, 15, s_bool);
        set_u16(&mut rc_sub, 17, s_int);
        set_u16(&mut rc_sub, 19, s_arg);
        b.push_row(t_cb, rc_sub);

        // Enum: AccessoryType
        let mut ren = blank_row();
        set_u16(&mut ren, 0, s_acc_type);
        set_u32(&mut ren, 4, 0);
        set_u16(&mut ren, 9, 1);
        b.push_row(t_enum, ren);

        // EnumItem: AccessoryType.TShirt = 9 with 2 legacy names
        let mut rei = blank_row();
        set_u16(&mut rei, 0, s_acc_type);
        set_u16(&mut rei, 2, s_tshirt);
        set_u32(&mut rei, 4, 0);
        rei[8] = 2;
        set_u32(&mut rei, 9, 9);
        b.push_row(t_enum_item, rei);

        let mut rei_l1 = blank_row();
        set_u32(&mut rei_l1, 4, U32_SENTINEL);
        set_u16(&mut rei_l1, 15, s_teeshirt);
        b.push_row(t_enum_item, rei_l1);

        let mut rei_l2 = blank_row();
        set_u32(&mut rei_l2, 4, U32_SENTINEL);
        set_u16(&mut rei_l2, 15, s_shirt_old);
        b.push_row(t_enum_item, rei_l2);

        // Type: Vector3
        let mut rt = blank_row();
        set_u16(&mut rt, 0, s_vec3);
        set_u32(&mut rt, 4, 0);
        rt[14] = cat_dt | (NIBBLE_SENTINEL << 4);
        b.push_row(t_type, rt);

        let raw = b.build();
        let db = ParsedRefDb::parse(&raw).expect("synthetic search.db should parse");

        // Classes
        assert_eq!(db.classes.len(), 2);
        let part_idx = db.class_index["part"];
        let part = &db.classes[part_idx];
        assert_eq!(part.name, "Part");
        assert!(!part.removed);
        assert_eq!(part.tags, vec!["Service"]);
        assert_eq!(part.memory_category.as_deref(), Some("BaseParts"));
        assert_eq!(part.superclasses, vec!["BasePart", "Instance"]);
        assert_eq!(part.subclasses, vec!["Seat"]);
        assert_eq!(part.member_count, 4);

        let old = &db.classes[db.class_index["oldclass"]];
        assert!(old.removed);
        assert_eq!(old.tags, vec!["Deprecated"]);

        // Property
        assert_eq!(db.properties.len(), 1);
        let prop = &db.properties[db.props_by_class["part"][0]];
        assert_eq!(prop.name, "Shape");
        assert!(!prop.can_save);
        assert!(prop.can_load);
        assert_eq!(prop.read_security.as_deref(), Some("PluginSecurity"));
        assert_eq!(prop.write_security.as_deref(), Some("RobloxScriptSecurity"));
        assert_eq!(prop.thread_safety.as_deref(), Some("ReadSafe"));
        assert_eq!(prop.value_type.name, "PartType");
        assert_eq!(prop.value_type.category.as_deref(), Some("Enum"));
        assert_eq!(prop.category.as_deref(), Some("Part"));
        assert_eq!(prop.default.as_deref(), Some("Block"));
        assert_eq!(prop.tags, vec!["NotReplicated"]);

        // Function
        assert_eq!(db.functions.len(), 1);
        let func = &db.functions[db.funcs_by_class["part"][0]];
        assert_eq!(func.name, "FindFirstChild");
        assert_eq!(func.security, None);
        assert_eq!(func.thread_safety.as_deref(), Some("ReadSafe"));
        assert_eq!(func.returns.len(), 1);
        assert_eq!(func.returns[0].name, "Instance");
        assert!(func.returns[0].optional);
        assert_eq!(func.parameters.len(), 2);
        assert_eq!(func.parameters[0].name, "name");
        assert!(!func.parameters[0].value_type.optional);
        assert_eq!(func.parameters[1].name, "recursive");
        assert!(func.parameters[1].value_type.optional);
        assert_eq!(func.parameters[1].default.as_deref(), Some("false"));

        // Event
        assert_eq!(db.events.len(), 1);
        let ev = &db.events[db.events_by_class["part"][0]];
        assert_eq!(ev.name, "Touched");
        assert_eq!(ev.thread_safety.as_deref(), Some("Unsafe"));
        assert_eq!(ev.parameters.len(), 1);
        assert_eq!(ev.parameters[0].name, "otherPart");

        // Callback (combined return + param on single sub-row defensively supported!)
        assert_eq!(db.callbacks.len(), 1);
        let cb = &db.callbacks[db.callbacks_by_class["part"][0]];
        assert_eq!(cb.name, "OnInvoke");
        assert_eq!(cb.security, None);
        assert_eq!(cb.thread_safety, None);
        assert_eq!(cb.returns.len(), 1);
        assert_eq!(cb.returns[0].name, "bool");
        assert_eq!(cb.parameters.len(), 1);
        assert_eq!(cb.parameters[0].name, "arg");
        assert_eq!(cb.parameters[0].value_type.name, "int");

        // Enum & EnumItem
        assert_eq!(db.enums.len(), 1);
        assert_eq!(db.enums[db.enum_index["accessorytype"]].item_count, 1);
        let item = &db.enum_items[db.items_by_enum["accessorytype"][0]];
        assert_eq!(item.name, "TShirt");
        assert_eq!(item.value, 9);
        assert_eq!(item.legacy_names, vec!["TeeShirt", "ShirtOld"]);

        // Type
        assert_eq!(db.types.len(), 1);
        let ty = &db.types[db.type_index["vector3"]];
        assert_eq!(ty.category.as_deref(), Some("DataType"));

        // Stats (empty strings excluded from known_secs/known_safes)
        let stats = db.stats();
        assert_eq!(stats.classes_present, 1);
        assert_eq!(stats.classes_removed, 1);
        assert_eq!(
            stats.known_security_levels,
            vec!["PluginSecurity", "RobloxScriptSecurity"]
        );
        assert_eq!(stats.known_thread_safety_levels, vec!["ReadSafe", "Unsafe"]);
    }

    #[test]
    fn rejects_truncated_header() {
        let err = ParsedRefDb::parse(&[0, 1, 2]).unwrap_err();
        assert!(err.to_string().contains("parse error"));
    }
}
