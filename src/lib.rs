//! Host-side import of FSP UPD layouts. Generated code is `no_std`.

mod binary;
mod bsf;
mod emit;
mod header;

pub use binary::{Component, Kind, components};
use header::{Form, Member, Records, opaque, scalar};
use std::{
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct Error(String);

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Leave documented numeric choices and bit masks as integers.
    pub raw: bool,
}

pub struct Generated {
    pub rust: String,
    /// A C ABI check using the vendor headers, if they were available.
    pub c_check: Option<String>,
    pub defaults_offset: usize,
    pub defaults_len: usize,
    pub fields: usize,
    pub enums: usize,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
struct Field {
    item: Member,
    c_path: String,
    explicit_choices: Vec<(u64, String)>,
    closed_enum: bool,
    offset: usize,
    rust: &'static str,
    width: usize,
    count: usize,
}

fn text(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|e| Error::new(format!("{}: {e}", path.display())))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn signature_name(kind: Kind) -> String {
    match kind {
        Kind::Legacy => "FSP_UPD_SIGNATURE".into(),
        kind => format!("{}_SIGNATURE", kind.c_record()),
    }
}

fn legacy_defaults<'a>(
    component: &Component<'a>,
    expected: [u8; 8],
    size: usize,
) -> Result<(&'a [u8], usize)> {
    let offset = if component.defaults.starts_with(&expected) {
        component.cfg_offset - component.component_offset
    } else {
        binary::u32_at(component.defaults, 12)
            .ok_or_else(|| Error::new("missing legacy VPD UPD pointer"))? as usize
    };
    let end = offset
        .checked_add(size)
        .ok_or_else(|| Error::new("legacy UPD length overflow"))?;
    let defaults = component
        .image
        .get(offset..end)
        .filter(|b| b.starts_with(&expected))
        .ok_or_else(|| Error::new("legacy UPD range/signature does not match header"))?;
    Ok((defaults, component.component_offset + offset))
}

struct Layout<'a> {
    records: &'a Records,
    defaults: &'a [u8],
    ptr_width: usize,
    fields: Vec<Field>,
    warnings: Vec<String>,
}

impl Layout<'_> {
    fn arch_width(&self, m: &Member, offset: usize) -> Option<usize> {
        Some(match m.c_type.as_str() {
            "FSP_UPD_HEADER" => 32,
            "FSPM_ARCH_UPD" => 32,
            "FSPT_ARCH_UPD" | "FSPS_ARCH_UPD" => 32,
            "FSPM_ARCH2_UPD" | "FSPT_ARCH2_UPD" | "FSPS_ARCH2_UPD" | "FSPI_ARCH_UPD" => {
                let size = binary::u32_at(self.defaults, offset.checked_add(4)?)? as usize;
                if !matches!(size, 24 | 32 | 48 | 64) {
                    return None;
                }
                size
            }
            _ => return None,
        })
    }

    // Standardized FSPM_ARCH(2)_UPD layouts from IntelFsp2Pkg/FspEas/FspApi.h.
    // Older and architecture-specific layouts we cannot identify stay opaque.
    fn memory_arch_fields(&mut self, m: &Member, offset: usize, width: usize, path: &str) {
        let fields: &[(&str, &str, usize, &str)] = match (m.c_type.as_str(), width, self.ptr_width)
        {
            ("FSPM_ARCH_UPD", 32, 4) => &[
                (
                    "Revision",
                    "UINT8",
                    0,
                    "Architecture UPD revision, not the FSP information header revision.",
                ),
                (
                    "NvsBufferPtr",
                    "UINT32",
                    4,
                    "Address of training data. Zero means no saved data.",
                ),
                (
                    "StackBase",
                    "UINT32",
                    8,
                    "Base of the temporary memory region available to FSP-M.",
                ),
                (
                    "StackSize",
                    "UINT32",
                    12,
                    "Size of the temporary memory region in bytes.",
                ),
                (
                    "BootLoaderTolumSize",
                    "UINT32",
                    16,
                    "Bytes to reserve beneath the top of low usable memory.",
                ),
                ("BootMode", "UINT32", 20, "FSP boot mode."),
                (
                    "FspEventHandler",
                    "UINT32",
                    24,
                    "Optional IA-32 status callback address. Only valid for architecture UPD revision 2 or later.",
                ),
            ],
            ("FSPM_ARCH2_UPD", 64, _) => &[
                (
                    "Revision",
                    "UINT8",
                    0,
                    "Architecture UPD revision, not the FSP information header revision.",
                ),
                (
                    "NvsBufferPtr",
                    "UINT64",
                    8,
                    "Address of training data. Deprecated in FSP 2.4.",
                ),
                (
                    "StackBase",
                    "UINT64",
                    16,
                    "Base of the temporary memory region available to FSP-M.",
                ),
                (
                    "StackSize",
                    "UINT64",
                    24,
                    "Size of the temporary memory region in bytes.",
                ),
                (
                    "BootLoaderTolumSize",
                    "UINT32",
                    32,
                    "Bytes to reserve beneath the top of low usable memory.",
                ),
                ("BootMode", "UINT32", 36, "FSP boot mode."),
                (
                    "FspEventHandler",
                    "UINT64",
                    40,
                    "Optional FSP status callback address. Only valid for architecture UPD revision 2 or later.",
                ),
            ],
            _ => return,
        };
        for &(name, c_type, relative, doc) in fields {
            let (rust, width) = scalar(c_type).unwrap();
            let explicit_choices = if name == "BootMode" {
                vec![
                    (0x00, "Full Configuration".into()),
                    (0x01, "Minimal Configuration".into()),
                    (0x02, "Assuming No Configuration Changes".into()),
                    (0x03, "Full Configuration Plus Diagnostics".into()),
                    (0x04, "Default Settings".into()),
                    (0x05, "On S4 Resume".into()),
                    (0x06, "On S5 Resume".into()),
                    (0x07, "Mfg Mode Settings".into()),
                    (0x10, "On S2 Resume".into()),
                    (0x11, "On S3 Resume".into()),
                    (0x12, "On Flash Update".into()),
                    (0x20, "In Recovery Mode".into()),
                ]
            } else {
                Vec::new()
            };
            self.fields.push(Field {
                item: Member {
                    name: format!("Arch{name}"),
                    c_type: c_type.into(),
                    offset: None,
                    count: Some(1),
                    array: false,
                    doc: vec![doc.into()],
                    form: Form::Value,
                },
                c_path: format!("{path}.{name}"),
                closed_enum: !explicit_choices.is_empty(),
                explicit_choices,
                offset: offset + relative,
                rust,
                width,
                count: 1,
            });
        }
    }

    fn record(
        &mut self,
        name: &str,
        base: usize,
        depth: usize,
        prefix: &str,
    ) -> Result<Option<usize>> {
        if depth > 12 {
            return Err(Error::new("nested UPD record depth exceeded"));
        }
        let members = self
            .records
            .get(name)
            .ok_or_else(|| Error::new(format!("missing {name} declaration")))?;
        let mut next = Some(base);
        for m in members {
            if m.form == Form::Unsupported {
                self.warnings
                    .push(format!("{name}: unsupported `{}` left opaque", m.name));
                next = None;
                continue;
            }
            let Some(offset) = m.offset.or(next) else {
                self.warnings
                    .push(format!("{name}.{}: no proven offset", m.name));
                continue;
            };
            let c_path = format!("{prefix}{}", m.name);
            let primitive = match m.form {
                Form::Pointer if self.ptr_width == 8 => Some(("u64", 8)),
                Form::Pointer | Form::Pointer32 => Some(("u32", 4)),
                Form::Value | Form::Unsupported => scalar(&m.c_type),
            };
            if let Some((rust, width, count)) = primitive.and_then(|(r, w)| Some((r, w, m.count?)))
            {
                let end = width
                    .checked_mul(count)
                    .and_then(|n| offset.checked_add(n))
                    .ok_or_else(|| Error::new(format!("field size overflow for {}", m.name)))?;
                next = Some(end);
                if count != 0 && !opaque(&m.name) {
                    self.fields.push(Field {
                        item: m.clone(),
                        c_path,
                        explicit_choices: Vec::new(),
                        closed_enum: false,
                        offset,
                        rust,
                        width,
                        count,
                    });
                }
            } else if self.records.get(&m.c_type).is_some()
                && m.count == Some(1)
                && !opaque(&m.name)
            {
                let member = if m.array {
                    format!("{c_path}[0].")
                } else {
                    format!("{c_path}.")
                };
                next = self.record(&m.c_type, offset, depth + 1, &member)?;
            } else if let Some(width) = self.arch_width(m, offset) {
                // The architecture prefix is versioned independently from the SKU.
                next = offset.checked_add(width);
                if next.is_some_and(|end| end <= self.defaults.len()) {
                    self.memory_arch_fields(m, offset, width, &c_path);
                }
            } else {
                self.warnings.push(format!(
                    "{name}.{}: unsupported {} left opaque",
                    m.name, m.c_type
                ));
                next = None;
            }
        }
        Ok(next)
    }
}

/// Sort the fields and reject any that overlap or leave `start..size`.
fn check_extents(fields: &mut [Field], start: usize, size: usize) -> Result<()> {
    fields.sort_by_key(|f| f.offset);
    let mut edge = start;
    for field in fields {
        if field.offset < edge {
            return Err(Error::new(format!(
                "overlapping field {} at {:#x}",
                field.item.name, field.offset
            )));
        }
        edge = field.offset + field.count * field.width;
        if edge > size {
            return Err(Error::new(format!(
                "field {} exceeds its record",
                field.item.name
            )));
        }
    }
    Ok(())
}

/// A record that an UPD, or another table, points at.
struct Table {
    name: String,
    size: usize,
    fields: Vec<Field>,
}

fn pointees<'a>(fields: &'a [Field], records: &'a Records) -> impl Iterator<Item = String> + 'a {
    fields
        .iter()
        .filter(|f| matches!(f.item.form, Form::Pointer | Form::Pointer32))
        .filter(|f| records.get(&f.item.c_type).is_some())
        .map(|f| f.item.c_type.clone())
}

fn table(name: &str, records: &Records, ptr_width: usize) -> Result<Table> {
    let mut layout = Layout {
        records,
        defaults: &[],
        ptr_width,
        fields: Vec::new(),
        warnings: Vec::new(),
    };
    let size = layout.record(name, 0, 0, &format!("{name}."))?;
    let (Some(size), None) = (size, layout.warnings.first()) else {
        return Err(Error::new(layout.warnings.join("; ")));
    };
    check_extents(&mut layout.fields, 0, size)?;
    Ok(Table {
        name: name.to_owned(),
        size,
        fields: layout.fields,
    })
}

/// Every table reachable from the UPD, and why any was left out.
fn tables(records: &Records, upd: &Layout<'_>) -> (Vec<Table>, Vec<String>) {
    let (mut found, mut warnings) = (Vec::new(), Vec::new());
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = pointees(&upd.fields, records).collect();
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        match table(&name, records, upd.ptr_width) {
            Ok(table) => {
                pending.extend(pointees(&table.fields, records));
                found.push(table);
            }
            Err(e) => warnings.push(format!("table {name} skipped: {e}")),
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    (found, warnings)
}

/// Generate a view of one component with its matching public headers.
pub fn generate(c: &Component<'_>, header_path: &Path, options: Options) -> Result<Generated> {
    let source = text(header_path)?;
    let include_path = header_path.with_file_name("FspUpd.h");
    let includes = if c.kind == Kind::Legacy {
        String::new()
    } else {
        text(&include_path)?
    };
    let records = header::parse(&source, &includes);
    let sig = header::signatures(&format!("{source}\n{includes}"));
    let sig_name = signature_name(c.kind);
    let signature = *sig
        .get(&sig_name)
        .ok_or_else(|| Error::new(format!("missing {sig_name}")))?;
    let mut defaults = c.defaults;
    let mut defaults_offset = c.cfg_offset;
    if c.kind == Kind::Legacy {
        let root = records
            .get(c.kind.c_record())
            .and_then(|m| m.last())
            .ok_or_else(|| Error::new("legacy UPD extent not documented"))?;
        let len = scalar(&root.c_type)
            .and_then(|(_, w)| w.checked_mul(root.count?))
            .and_then(|w| root.offset?.checked_add(w))
            .ok_or_else(|| Error::new("legacy UPD size not documented"))?;
        (defaults, defaults_offset) = legacy_defaults(c, signature, len)?;
    }
    if !defaults.starts_with(&signature) {
        return Err(Error::new(format!(
            "{} does not match image UPD signature",
            header_path.display()
        )));
    }
    let mut layout = Layout {
        records: &records,
        defaults,
        ptr_width: if c.x64 { 8 } else { 4 },
        fields: Vec::new(),
        warnings: Vec::new(),
    };
    let end = layout.record(c.kind.c_record(), 0, 0, "")?;
    if c.kind != Kind::Legacy && end != Some(defaults.len()) {
        return Err(Error::new(format!(
            "header UPD extent {end:x?} != binary CfgRegionSize {:#x}",
            defaults.len()
        )));
    }
    check_extents(&mut layout.fields, 8, defaults.len())?;
    let (mut rust, enums) = emit::render(c, signature, defaults, &layout.fields, options);
    let (tables, warnings) = tables(&records, &layout);
    layout.warnings.extend(warnings);
    for table in &tables {
        rust.push_str(&emit::table_entry(table));
    }
    if let Some(notice) = header::notice(&source) {
        rust.insert_str(0, &notice);
    }
    let c_check = Some(emit::c_check(
        c,
        header_path,
        defaults.len(),
        &layout.fields,
        &tables,
    ));
    Ok(Generated {
        rust,
        c_check,
        defaults_offset,
        defaults_len: defaults.len(),
        fields: layout.fields.len(),
        enums,
        warnings: layout.warnings,
    })
}

/// Generate byte-oriented views of legacy UPD/VPD regions with no public C headers.
/// BSF-only multi-byte fields stay byte arrays unless an explicit choice list gives the encoding.
pub fn generate_legacy_bsf(
    c: &Component<'_>,
    path: &Path,
    options: Options,
) -> Result<Vec<Generated>> {
    if c.kind != Kind::Legacy {
        return Err(Error::new("BSF-only generation is for legacy images"));
    }
    let source = text(path)?;
    let bsf = bsf::parse(&source)?;
    let mut generated = Vec::new();
    for r in bsf.regions.iter().filter(|r| !r.entries.is_empty()) {
        let at = if c.defaults.starts_with(&r.signature) {
            c.cfg_offset - c.component_offset
        } else {
            let mut candidates = c
                .image
                .windows(8)
                .enumerate()
                .filter(|(_, s)| *s == r.signature);
            let (at, _) = candidates.next().ok_or_else(|| {
                Error::new(format!(
                    "BSF anchor {:?} not found",
                    String::from_utf8_lossy(&r.signature)
                ))
            })?;
            if candidates.next().is_some() {
                return Err(Error::new(format!(
                    "ambiguous BSF anchor {:?}",
                    String::from_utf8_lossy(&r.signature)
                )));
            }
            at
        };
        let len = if at + c.component_offset == c.cfg_offset {
            c.defaults.len().max(r.size)
        } else {
            r.size
        };
        let defaults = at
            .checked_add(len)
            .and_then(|end| c.image.get(at..end))
            .ok_or_else(|| Error::new("BSF extent exceeds image"))?;
        let fields: Vec<_> = r
            .entries
            .iter()
            .filter(|e| !opaque(&e.name))
            .map(|e| {
                let choices = bsf.choices(&e.key);
                let (rust, width, count) = match (e.width, choices.len() >= 2 && !options.raw) {
                    (1, _) => ("u8", 1, 1),
                    (2, true) => ("u16", 2, 1),
                    (4, true) => ("u32", 4, 1),
                    (8, true) => ("u64", 8, 1),
                    (n, _) => ("u8", 1, n),
                };
                Field {
                    item: Member {
                        name: e.name.clone(),
                        c_type: String::new(),
                        offset: Some(e.offset),
                        count: Some(count),
                        array: count != 1,
                        doc: Vec::new(),
                        form: Form::Value,
                    },
                    c_path: String::new(),
                    explicit_choices: choices.to_vec(),
                    closed_enum: false,
                    offset: e.offset,
                    rust,
                    width,
                    count,
                }
            })
            .collect();
        let (mut rust, enums) = emit::render(c, r.signature, defaults, &fields, options);
        if let Some(notice) = header::notice(&source) {
            rust.insert_str(0, &notice);
        }
        generated.push(Generated {
            rust,
            c_check: None,
            defaults_offset: c.component_offset + at,
            defaults_len: defaults.len(),
            fields: fields.len(),
            enums,
            warnings: vec![
                "BSF-only legacy view; byte arrays preserve fields with no C type".into(),
            ],
        });
    }
    if generated.is_empty() {
        return Err(Error::new("no named legacy BSF regions"));
    }
    Ok(generated)
}

pub fn find_bsf(image: &Path) -> Option<PathBuf> {
    let dir = image.parent()?;
    let mut entries: Vec<_> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bsf"))
        })
        .collect();
    if entries.len() == 1 {
        return entries.pop();
    }
    entries
        .into_iter()
        .find(|p| p.file_stem() == image.file_stem())
}

/// Search the conventional public package layout, not unrelated include trees.
pub fn find_header(image: &Path, kind: Kind) -> Option<PathBuf> {
    let parent = image.parent()?;
    let flavor = parent.file_name()?;
    let base = if flavor.eq_ignore_ascii_case("FspBin") {
        parent.parent()?
    } else if parent.parent()?.file_name()?.eq_ignore_ascii_case("FspBin") {
        parent.parent()?.parent()?
    } else {
        parent
    };
    let candidates = [
        base.join("Include").join(flavor).join(kind.header()),
        base.join("Include").join(kind.header()),
        parent.join(kind.header()),
    ];
    candidates.into_iter().find(|p| p.is_file())
}
