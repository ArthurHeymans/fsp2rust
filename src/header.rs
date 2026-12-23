//! Parse Intel's generated (offset-annotated) headers, not general C.

use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

static RECORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?ms)^[ \t]*typedef[ \t]+struct(?:[ \t]+\w+)?[ \t\r\n]*\{(.*?)^[ \t]*\}[ \t]*(\w+)[ \t]*;"
).unwrap()
});
/// Splits a record body into statements: a doc comment, another comment or `;`.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/\*\*(?P<doc>(?:[^*]|\*+[^*/])*)\*+/|//[^\n]*|/\*(?:[^*]|\*+[^*/])*\*+/|;")
        .unwrap()
});
static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^\s*
        (?:PTR_32B\(\s*(?P<pointee>\w+)\s*\)|(?P<type>[A-Za-z_]\w*)(?P<star>\s*\*)?)
        \s*\b(?P<name>[A-Za-z_]\w*)\s*(?:\[\s*(?P<count>\w+)\s*\])?\s*$",
    )
    .unwrap()
});
static OFFSET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^Offset\s+(0x[0-9a-f]+)\b").unwrap());
// Choice clauses can appear at the start of a line or inline after punctuation
// or introducer words (e.g. `Available options: 0:CS0, 1:CS1`, `Support.0: Disable; 1: Enable`).
static COLON_CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\n,;:.]|\b(?:are|options|modes|values))\s*(0x[0-9a-f]+|[0-9]+)\s*:")
        .unwrap()
});
// Spaced dash choices such as `Valid values 0 - 1ns , 1 - 32ns` or `0 - Auto, 2-Gear 2`.
// Labels are checked in code so numeric ranges like `0-200` are never mistaken for choices.
static DASH_CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\n,;:.]|\b(?:are|options|modes|values))\s*(0x[0-9a-f]+|[0-9]+)\s*-\s*")
        .unwrap()
});
// Equals choices such as `0=Disable (default), 1=Apply ...`.
static EQUALS_CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\n,;:.]|\b(?:are|options|modes|values|where))\s*(0x[0-9a-f]+|[0-9]+)\s*=\s*",
    )
    .unwrap()
});
// Stop a choice label at a sentence boundary (`. ` or `.Capital` like `.For all VR Indexes`),
// a newline followed by `$EN_DIS`, or a semicolon/comma before trailing prose.
// Decimal points like `1.5Gbps` are followed by a digit and stay intact.
static CHOICE_LABEL_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\.\s+|\.[A-Z]|\n\s*\$)").unwrap());
// Trailing prose after the final choice in a list often follows `, `, `; `, or ` - `.
static LAST_CHOICE_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[,;]\s+|\s+-\s+)").unwrap());
static FRACTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d/\d").unwrap());
// Vendor formats include `BIT0: RAM`, `BIT0-RAM`, `[BIT0] - RAM`, `Bit[0]: RAM`,
// and `BIT0-1: Reserved` / `Bit[3:1]: Reserved`. Require an explicit label separator,
// not a passing mention, and allow the list after punctuation or `BitMask where ...`.
static BIT_CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\n,;:.]|\bwhere)\s*\[?bit\s*\[?(\d+)(?:\s*[-–:]\s*(\d+))?\]?\s*[:–-]")
        .unwrap()
});
static BIT_LABEL_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\.\s+|\n\s*\$)").unwrap());
static BIT_VALUE_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:0x[0-9a-fA-F]+|[0-9]+)\s*\(").unwrap());
static SIGNATURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^\s*#define\s+(\w+SIGNATURE)\s+(0x[0-9a-f]+)\b").unwrap());
static DEFINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*#define[ \t]+(\w+)\b(.*)$").unwrap());

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Member {
    pub name: String,
    pub c_type: String,
    pub offset: Option<usize>,
    pub count: Option<usize>,
    pub array: bool,
    pub doc: Vec<String>,
    pub form: Form,
}

/// How a member is declared, which decides its width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Form {
    Value,
    /// A C pointer, as wide as the image's architecture.
    Pointer,
    /// `PTR_32B(type)`: 32 bits wide for every architecture.
    Pointer32,
    /// Not understood (bit-field, union, qualifier, ...). Its size is unknown,
    /// so nothing after it has an offset unless the header states one.
    Unsupported,
}

impl Member {
    /// Recognize lists of named, independently settable bits. Never make a
    /// multi-bit selector into a flag or infer names from the storage width.
    pub fn flags(&self, width: usize) -> Vec<(u32, String)> {
        let doc = self.doc.join("\n").replace("<b>", "").replace("</b>", "");
        let mut clauses = BIT_CLAUSE.captures_iter(&doc).peekable();
        let mut flags = BTreeMap::new();
        while let Some(clause) = clauses.next() {
            let marker = clause.get(0).unwrap();
            let end = clauses
                .peek()
                .map_or(doc.len(), |next| next.get(0).unwrap().start());
            let raw = &doc[marker.end()..end];
            let raw = BIT_LABEL_END.split(raw).next().unwrap();
            let label = raw.trim().trim_end_matches([',', ';', '.']);
            let lower = label.to_ascii_lowercase();
            let reserved = ["reserved", "unused", "not used"]
                .iter()
                .any(|prefix| lower.starts_with(prefix));
            let Ok(bit) = clause[1].parse::<u32>() else {
                return Vec::new();
            };
            if bit as usize >= width * 8 {
                return Vec::new();
            }
            if let Some(last) = clause.get(2) {
                // Reserved spans may appear in an otherwise valid list.
                if !reserved
                    || !last
                        .as_str()
                        .parse::<usize>()
                        .is_ok_and(|n| n >= bit as usize && n < width * 8)
                {
                    return Vec::new();
                }
                continue;
            }
            if reserved {
                continue;
            }
            if label.is_empty()
                || label.len() > 80
                || label.contains([':', '=', '[', ']'])
                || BIT_VALUE_LABEL.is_match(label)
            {
                continue;
            }
            let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
            if flags
                .insert(bit, label.clone())
                .is_some_and(|prev| prev != label)
            {
                return Vec::new();
            }
        }
        // Two independent named bits distinguish a mask from incidental prose.
        if flags.len() < 2 {
            return Vec::new();
        }
        flags.into_iter().collect()
    }

    pub fn has_en_dis(&self) -> bool {
        self.doc.iter().any(|d| d == "$EN_DIS")
    }

    fn parse_choices(doc: &str, pattern: &Regex, dash_mode: bool) -> Vec<(u64, String)> {
        if doc.to_ascii_lowercase().contains("define default value") {
            return Vec::new();
        }
        let mut clauses = pattern.captures_iter(doc).peekable();
        let mut choices: BTreeMap<u64, String> = BTreeMap::new();
        while let Some(clause) = clauses.next() {
            let marker = clause.get(0).unwrap();
            let is_last = clauses.peek().is_none();
            let end = clauses
                .peek()
                .map_or(doc.len(), |next| next.get(0).unwrap().start());
            let raw = &doc[marker.end()..end];
            // If this is an equals-clause and the very next char is `=`, it was `==`.
            if raw.starts_with('=') {
                return Vec::new();
            }
            let raw = CHOICE_LABEL_END.split(raw).next().unwrap();
            let raw = if is_last {
                LAST_CHOICE_TAIL.split(raw).next().unwrap()
            } else {
                raw
            };
            let label = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = label.trim_end_matches([',', ';', '.']).trim();
            // All-or-nothing: never silently drop a clause and emit a partial set.
            if label.is_empty()
                || label.len() > 64
                || label.contains(['=', ':', '[', ']', '*', '^'])
                || FRACTION.is_match(label)
            {
                return Vec::new();
            }
            if dash_mode && label.chars().all(|c| c.is_ascii_digit() || c == '.') {
                // Reject pure numeric range endpoints like `0-200` or `0-63999`.
                return Vec::new();
            }
            let Some(value) = number(&clause[1]) else {
                return Vec::new();
            };
            if let Some(prev) = choices.get(&value) {
                if !prev.eq_ignore_ascii_case(label) {
                    return Vec::new();
                }
            } else {
                choices.insert(value, label.to_string());
            }
        }
        if choices.len() < 2 {
            return Vec::new();
        }
        // Reject continuous numeric scales such as `0=Minimal, 1000=Maximum`.
        let lower_labels: Vec<_> = choices.values().map(|l| l.to_ascii_lowercase()).collect();
        if lower_labels.iter().any(|l| l.contains("minimal"))
            && lower_labels.iter().any(|l| l.contains("maximum"))
        {
            return Vec::new();
        }
        choices.into_iter().collect()
    }

    pub fn choices(&self) -> Vec<(u64, String)> {
        let doc = self
            .doc
            .iter()
            .filter(|d| d.as_str() != "$EN_DIS")
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .replace("<b>", "")
            .replace("</b>", "");
        let lower = doc.to_ascii_lowercase();
        // Never treat a bitmask field (e.g. `CpuPcieRpEnableMask`, "One bit for each port")
        // as an enumeration of 0/1 values.
        if self.name.to_ascii_lowercase().contains("mask")
            || lower.contains("one bit for each")
            || lower.contains("bitmask")
        {
            return Vec::new();
        }
        let choices = Self::parse_choices(&doc, &COLON_CHOICE, false);
        if !choices.is_empty() {
            return choices;
        }
        if !lower.contains("...") && !lower.contains("increments") {
            let choices = Self::parse_choices(&doc, &DASH_CHOICE, true);
            if !choices.is_empty() {
                return choices;
            }
            if !lower.contains("range") && !lower.contains("units") {
                let choices = Self::parse_choices(&doc, &EQUALS_CHOICE, false);
                if !choices.is_empty() {
                    return choices;
                }
            }
        }
        if self.has_en_dis() {
            return vec![(0, "Disabled".into()), (1, "Enabled".into())];
        }
        Vec::new()
    }
}

#[derive(Debug, Default)]
pub(crate) struct Records(BTreeMap<String, Vec<Member>>);

impl Records {
    pub fn get(&self, name: &str) -> Option<&Vec<Member>> {
        self.0.get(&canonical(name))
    }
}

/// Intel spells the configuration records both `FSP_M_CONFIG` and
/// `FSPM_CONFIG`; a header may declare one and use the other.
fn canonical(name: &str) -> String {
    name.strip_prefix("FSP_")
        .filter(|rest| {
            matches!(
                *rest,
                "T_CONFIG" | "M_CONFIG" | "S_CONFIG" | "I_CONFIG" | "O_CONFIG"
            )
        })
        .map_or_else(|| name.to_owned(), |rest| format!("FSP{rest}"))
}

pub(crate) fn number(s: &str) -> Option<u64> {
    if let Some(digits) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(digits, 16).ok()
    } else {
        s.parse().ok()
    }
}

/// Preserve leading redistribution notices when carrying Intel comments into generated Rust.
pub(crate) fn notice(source: &str) -> Option<String> {
    let source = source.trim_start_matches('\u{feff}').trim_start();
    let body = source.strip_prefix("/*")?.split_once("*/")?.0;
    if !(body.contains("Copyright") || body.contains("SPDX-License-Identifier")) {
        return None;
    }
    let text = body.lines().map(|line| format!("// {line}\n")).collect();
    Some(text)
}

pub(crate) fn signatures(source: &str) -> BTreeMap<String, [u8; 8]> {
    SIGNATURE
        .captures_iter(source)
        .filter_map(|m| Some((m[1].to_owned(), number(&m[2])?.to_le_bytes())))
        .collect()
}

/// The statements of a record body, each with the doc comments before it.
fn statements(body: &str) -> Vec<(String, Vec<&str>)> {
    let mut found = Vec::new();
    let (mut declaration, mut docs, mut last) = (String::new(), Vec::new(), 0);
    for token in TOKEN.captures_iter(body) {
        let whole = token.get(0).unwrap();
        declaration.push_str(&body[last..whole.start()]);
        last = whole.end();
        if whole.as_str() == ";" {
            found.push((std::mem::take(&mut declaration), std::mem::take(&mut docs)));
            continue;
        }
        if let Some(text) = token.name("doc") {
            // `/**<` documents the member before it.
            if declaration.trim().is_empty() && !text.as_str().starts_with('<') {
                docs.push(text.as_str());
            }
        }
        declaration.push(' ');
    }
    declaration.push_str(&body[last..]);
    found.push((declaration, docs));
    found.retain(|(declaration, _)| !declaration.trim().is_empty());
    found
}

/// The documented offset and the remaining lines of a doc comment.
fn document(text: &str) -> (Option<usize>, Vec<String>) {
    let mut doc: Vec<_> = text
        .lines()
        .map(|line| line.trim().trim_start_matches('*').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let offset = doc
        .first()
        .and_then(|d| OFFSET.captures(d))
        .and_then(|v| usize::try_from(number(&v[1])?).ok());
    if doc
        .first()
        .is_some_and(|s| s.eq_ignore_ascii_case("N/A") || OFFSET.is_match(s))
    {
        if let Some(title) = doc[0].split_once(" - ").map(|(_, title)| title.to_owned()) {
            doc[0] = title;
        } else {
            doc.remove(0);
        }
    }
    (offset, doc)
}

fn unsupported(declaration: &str, offset: Option<usize>, doc: Vec<String>) -> Member {
    Member {
        name: declaration.split_whitespace().collect::<Vec<_>>().join(" "),
        c_type: String::new(),
        offset,
        count: None,
        array: false,
        doc,
        form: Form::Unsupported,
    }
}

fn member(declaration: &str, docs: &[&str], constants: &BTreeMap<&str, Option<usize>>) -> Member {
    let (offsets, docs): (Vec<_>, Vec<_>) = docs.iter().map(|doc| document(doc)).unzip();
    let doc = docs.concat();
    let mut offsets = offsets.into_iter().flatten();
    let offset = offsets.next();
    if offsets.any(|other| Some(other) != offset) {
        let conflict = format!("{} (conflicting offsets)", declaration.trim());
        return unsupported(&conflict, None, doc);
    }
    let Some(m) = DECLARATION.captures(declaration) else {
        return unsupported(declaration, offset, doc);
    };
    let (c_type, form) = match (m.name("pointee"), m.name("star")) {
        (Some(pointee), _) => (pointee.as_str(), Form::Pointer32),
        (None, Some(_)) => (&m["type"], Form::Pointer),
        (None, None) => (&m["type"], Form::Value),
    };
    Member {
        name: m["name"].to_owned(),
        c_type: c_type.to_owned(),
        offset,
        count: m.name("count").map_or(Some(1), |c| {
            number(c.as_str())
                .and_then(|n| usize::try_from(n).ok())
                .or_else(|| constants.get(c.as_str()).copied().flatten())
        }),
        array: m.name("count").is_some(),
        doc,
        form,
    }
}

pub(crate) fn parse(text: &str, includes: &str) -> Records {
    // `#if` is not evaluated: a name defined twice with different values has none.
    let mut constants = BTreeMap::new();
    for m in DEFINE
        .captures_iter(text)
        .chain(DEFINE.captures_iter(includes))
    {
        let value = m.get(2).unwrap().as_str();
        let value = value.split("//").next().unwrap();
        let value = value.split("/*").next().unwrap().trim();
        let value = number(value).and_then(|n| usize::try_from(n).ok());
        constants
            .entry(m.get(1).unwrap().as_str())
            .and_modify(|known| {
                if *known != value {
                    *known = None;
                }
            })
            .or_insert(value);
    }
    let mut records = BTreeMap::new();
    for r in RECORD.captures_iter(text) {
        let members: Vec<_> = statements(r.get(1).unwrap().as_str())
            .iter()
            .map(|(declaration, docs)| member(declaration, docs, &constants))
            .collect();
        records
            .entry(canonical(&r[2]))
            .and_modify(|known| {
                if *known != members {
                    *known = vec![unsupported("conflicting declarations", None, Vec::new())];
                }
            })
            .or_insert(members);
    }
    Records(records)
}

pub(crate) fn scalar(c_type: &str) -> Option<(&'static str, usize)> {
    Some(match c_type {
        "UINT8" | "BOOLEAN" | "CHAR8" => ("u8", 1),
        "INT8" => ("i8", 1),
        "UINT16" | "CHAR16" => ("u16", 2),
        "INT16" => ("i16", 2),
        "UINT32" => ("u32", 4),
        "INT32" => ("i32", 4),
        "UINT64" | "EFI_PHYSICAL_ADDRESS" | "EFI_VIRTUAL_ADDRESS" => ("u64", 8),
        "INT64" => ("i64", 8),
        _ => return None,
    })
}

pub(crate) fn opaque(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "unused",
        "reserved",
        "rsvd",
        "padding",
        "updterminator",
        "pcdregionterminator",
        "signature",
        "pcdpad",
    ]
    .iter()
    .any(|k| name.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_only_accept_explicit_single_bits() {
        let mut member = Member {
            name: "PreBootDmaMask".into(),
            c_type: "UINT8".into(),
            offset: Some(0),
            count: Some(1),
            array: false,
            form: Form::Value,
            doc: vec![
                "BIT0: Enable IOMMU during boot, BIT1: Enable IOMMU when transfer control to OS"
                    .into(),
                "BIT6: Reserved".into(),
            ],
        };
        assert_eq!(
            member.flags(1),
            vec![
                (0, "Enable IOMMU during boot".into()),
                (1, "Enable IOMMU when transfer control to OS".into())
            ]
        );
        for (comment, expected) in [
            (
                "Debug Interfaces. BIT0-RAM, BIT1-UART, BIT3-USB3, BIT4-Serial IO,\nBIT5-TraceHub, BIT2 - Not used.",
                vec![
                    (0, "RAM"),
                    (1, "UART"),
                    (3, "USB3"),
                    (4, "Serial IO"),
                    (5, "TraceHub"),
                ],
            ),
            (
                "Enable rail in: BIT0:S0i1/S0i2, BIT1:S0i3, BIT2:S3",
                vec![(0, "S0i1/S0i2"), (1, "S0i3"), (2, "S3")],
            ),
            (
                "Sx: BIT0-1:Reserved, BIT2:S3, BIT3:S4",
                vec![(2, "S3"), (3, "S4")],
            ),
            (
                "Populate first. Bit0: MC0 DIMM0, Bit1:\n MC0 DIMM1, Bit2: MC1 DIMM0. Set at boot.",
                vec![(0, "MC0 DIMM0"), (1, "MC0 DIMM1"), (2, "MC1 DIMM0")],
            ),
            (
                "[BIT0] - WoV; [BIT1] - BT Sideband; [BIT2] - 0: Off, 1: On.",
                vec![(0, "WoV"), (1, "BT Sideband")],
            ),
            (
                "Bit[0]: Enable Lpmode0p5, Bit[1]: Enable Lpmode2, Bit[2]: Enable Lpmode3",
                vec![
                    (0, "Enable Lpmode0p5"),
                    (1, "Enable Lpmode2"),
                    (2, "Enable Lpmode3"),
                ],
            ),
        ] {
            member.doc = comment.lines().map(str::to_owned).collect();
            assert_eq!(
                member.flags(1),
                expected
                    .into_iter()
                    .map(|(bit, label)| (bit, label.into()))
                    .collect::<Vec<_>>(),
                "{comment}"
            );
        }
        for bad in [
            "BIT0: Enable DMA; BIT0: Enable UART, BIT1: Enable audio",
            "BIT8: Enable DMA, BIT0: UART, BIT1: I2C",
            "BIT0-1: Enable DMA, BIT2: UART, BIT3: I2C",
            "BITS [3:1]: Output mode",
            "Moves to BIT0: when active",
            "0:BIT6, 1:BIT7, 2:BIT8",
        ] {
            member.doc = vec![bad.into()];
            assert!(member.flags(1).is_empty(), "{bad}");
        }
    }

    /// A member that vanished would move every undocumented one after it.
    #[test]
    fn declarations_not_understood_are_kept_as_unsupported() {
        for declaration in [
            "UINT8 B, C;",
            "UINT8 B[1 + 1];",
            "UINT32 B : 4;",
            "UINT32 : 4;",
            "VOID (*B)(VOID);",
            "const UINT8 B;",
            "struct FOO B;",
            "VOID **B;",
            "union { UINT8 B; UINT16 C; } D;",
            "\n#if 1\n UINT8 B;",
        ] {
            let src = format!("typedef struct {{\n UINT8 A; {declaration} UINT8 Z;\n}} REC;");
            let r = parse(&src, "");
            let members = r.get("REC").unwrap();
            assert_eq!(members[1].form, Form::Unsupported, "{declaration}");
        }
    }

    #[test]
    fn comments_are_options_and_declarations_are_types() {
        let src = "typedef struct {\n/** Offset 0x0048 - SPD Data Length\n 0x100:256 Bytes, 0x200:512 Bytes, 0x400:1024 Bytes\n**/\n UINT16 MemorySpdDataLen;\n/** Offset 0x004a\n 0: Initialize; <b>1: Skip</b>\n $EN_DIS\n**/\n UINT8 SkipMpInit;\n/** Offset 0x004b */\n UINT16 RcompTarget[5];\n} FSP_M_CONFIG;";
        let r = parse(src, "");
        let fields = r.get("FSP_M_CONFIG").unwrap();
        assert_eq!(fields[0].offset, Some(0x48));
        assert_eq!(fields[0].choices()[1], (512, "512 Bytes".into()));
        assert_eq!(fields[1].choices()[1], (1, "Skip".into()));
        assert_eq!(fields[2].count, Some(5));
        let mut inline = fields[1].clone();
        inline.doc = vec![
            "The bootloader initializes processors first. </b>0: Initialize; <b>1: Skip".into(),
            "$EN_DIS".into(),
        ];
        assert_eq!(
            inline.choices(),
            vec![(0, "Initialize".into()), (1, "Skip".into())]
        );

        let mut wrapped = fields[1].clone();
        wrapped.doc = vec![
            "Available options: 0:CS0,".into(),
            "1:CS1. Extra prose.".into(),
        ];
        assert_eq!(
            wrapped.choices(),
            vec![(0, "CS0".into()), (1, "CS1".into())]
        );

        let mut no_space_dot = fields[1].clone();
        no_space_dot.doc = vec![
            "Enable/Disable Resizable BAR.0: Disable; 1: Enable; 2: Auto(Default).".into(),
            "$EN_DIS".into(),
        ];
        assert_eq!(
            no_space_dot.choices(),
            vec![
                (0, "Disable".into()),
                (1, "Enable".into()),
                (2, "Auto(Default)".into()),
            ]
        );

        let mut dash_choices = fields[1].clone();
        dash_choices.doc = vec!["Valid values 0 - 1ns , 1 - 32ns , 2 - 1024ns".into()];
        assert_eq!(
            dash_choices.choices(),
            vec![(0, "1ns".into()), (1, "32ns".into()), (2, "1024ns".into()),]
        );

        let mut numeric_range = fields[1].clone();
        numeric_range.doc = vec!["0(Default)=Minimal, 1000=Maximum".into()];
        assert!(numeric_range.choices().is_empty());

        let mut size_copy_paste = fields[1].clone();
        size_copy_paste.doc = vec![
            "Enable/Disable. 0: Disable, define default value of PrmrrSize , 1: enable".into(),
        ];
        assert!(size_copy_paste.choices().is_empty());

        // Mask fields must never become 0/1 choices.
        let mut mask_field = fields[1].clone();
        mask_field.name = "CpuPcieRpEnableMask".into();
        mask_field.doc = vec![
            "Enable/disable PCIE Root Ports. 0: disable, 1: enable. One bit for each port, bit0 for port1.".into(),
        ];
        assert!(mask_field.choices().is_empty());

        // Percentage labels are accepted when all clauses parse cleanly.
        let mut ssc = fields[1].clone();
        ssc.doc = vec!["Pcie Ref Pll SSC. 0x0: 0.0%, 0x1: 0.1%, 0xFE: Disable, 0xFF: Auto".into()];
        assert_eq!(
            ssc.choices(),
            vec![
                (0x0, "0.0%".into()),
                (0x1, "0.1%".into()),
                (0xfe, "Disable".into()),
                (0xff, "Auto".into()),
            ]
        );

        // Dash choices keep `1-1 Gear 1` and don't drop it.
        let mut gear = fields[1].clone();
        gear.doc = vec!["Gear Selection. 0 - Auto, 1-1 Gear 1, 2-Gear 2".into()];
        assert_eq!(
            gear.choices(),
            vec![
                (0, "Auto".into()),
                (1, "1 Gear 1".into()),
                (2, "Gear 2".into()),
            ]
        );

        // All-or-nothing: an overlong clause rejects the whole list instead of truncating it.
        let mut partial = fields[1].clone();
        partial.doc = vec![
            "0x0 = no overclocking, 0x1 = this label is deliberately far longer than sixty four characters so it must reject the whole list, 0x2 = elevated".into(),
        ];
        assert!(partial.choices().is_empty());
    }
}
