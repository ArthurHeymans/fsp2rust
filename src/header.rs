//! Parse Intel's generated (offset-annotated) headers, not general C.

use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

static RECORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?ms)^[ \t]*typedef[ \t]+struct(?:[ \t]+\w+)?[ \t\r\n]*\{(.*?)^[ \t]*\}[ \t]*(\w+)[ \t]*;"
).unwrap()
});
static MEMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)/\*\*(.*?)\*/\s*([A-Za-z_]\w*)(\s*\*)?\s+(\w+)\s*(?:\[\s*(\w+)\s*\])?\s*;")
        .unwrap()
});
static OFFSET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^Offset\s+(0x[0-9a-f]+)\b").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(0x[0-9a-f]+|[0-9]+)\s*:\s*(.+)$").unwrap());
// A period followed by whitespace can separate choices; a decimal point
// inside an option label (e.g. `<1.5Gbps`) must not split that choice.
static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[,;]\s*|\.\s+").unwrap());
// Vendor formats include `BIT0: RAM`, `BIT0-RAM`, `[BIT0] - RAM` and
// `BIT0-1: Reserved`. Require an explicit label separator, not a passing
// mention, and allow the list after punctuation or `BitMask where ...`.
static BIT_CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\n,;:.]|\bwhere)\s*\[?bit\s*(\d+)(?:\s*[-–]\s*(\d+))?\s*\]?\s*[:–-]")
        .unwrap()
});
static BIT_LABEL_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\.\s+|\n\s*\$)").unwrap());
static BIT_VALUE_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:0x[0-9a-fA-F]+|[0-9]+)\s*\(").unwrap());
static SIGNATURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?im)^\s*#define\s+(\w+SIGNATURE)\s+(0x[0-9a-f]+)\b").unwrap());
static CONSTANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^[ \t]*#define[ \t]+(\w+)[ \t]+(0x[0-9a-f]+|[0-9]+)\b").unwrap()
});

#[derive(Clone, Debug)]
pub(crate) struct Member {
    pub name: String,
    pub c_type: String,
    pub offset: Option<usize>,
    pub count: Option<usize>,
    pub array: bool,
    pub doc: Vec<String>,
    pub pointer: bool,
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

    pub fn documents_elements(&self) -> bool {
        self.doc.iter().any(|line| {
            let line = line.to_ascii_lowercase();
            // Some comments describe the entire array, not its element domain.
            line.contains(" each ")
                || line.contains(" per ")
                || line.starts_with("each ")
                || line.starts_with("per ")
        })
    }

    pub fn choices(&self) -> Vec<(u64, String)> {
        let mut choices = BTreeMap::new();
        for line in &self.doc {
            let line = line.replace("<b>", "").replace("</b>", "");
            // An explicit choice list can follow a sentence, as in SkipMpInit.
            // Don't treat a stray numeric clause in otherwise free-form prose as a list.
            let suffix = if NUMBER.is_match(&line) {
                line.as_str()
            } else if let Some((_, suffix)) = line.rsplit_once(". 0:") {
                &line[line.len() - suffix.len() - 2..]
            } else {
                continue;
            };
            let chunks: Vec<_> = SEP.split(suffix).filter(|s| !s.trim().is_empty()).collect();
            if !NUMBER.is_match(&line) && chunks.len() < 2 {
                continue;
            }
            let parsed: Option<Vec<_>> = chunks
                .iter()
                .map(|s| {
                    let m = NUMBER.captures(s.trim())?;
                    let label = m[2].trim().trim_end_matches('.');
                    // Reject masks, formulas, and incidental prose following a number.
                    if label.len() > 48 || label.contains(['=', ':', '%', '/', '[', ']']) {
                        return None;
                    }
                    Some((number(&m[1])?, label.to_string()))
                })
                .collect();
            if let Some(parsed) = parsed {
                for (value, label) in parsed {
                    if choices.get(&value).is_some_and(|prev| prev != &label) {
                        return Vec::new();
                    }
                    choices.insert(value, label);
                }
            }
        }
        if choices.len() >= 2 {
            return choices.into_iter().collect();
        }
        if (!self.array || self.documents_elements()) && self.doc.iter().any(|d| d == "$EN_DIS") {
            return vec![(0, "Disabled".into()), (1, "Enabled".into())];
        }
        Vec::new()
    }
}

pub(crate) type Records = BTreeMap<String, Vec<Member>>;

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

pub(crate) fn parse(text: &str, includes: &str) -> Records {
    let constants: BTreeMap<_, _> = CONSTANT
        .captures_iter(text)
        .chain(CONSTANT.captures_iter(includes))
        .filter_map(|m| {
            Some((
                m.get(1)?.as_str(),
                usize::try_from(number(m.get(2)?.as_str())?).ok()?,
            ))
        })
        .collect();
    RECORD
        .captures_iter(text)
        .map(|r| {
            let members = MEMBER
                .captures_iter(r.get(1).unwrap().as_str())
                .map(|m| {
                    let mut doc: Vec<_> = m[1]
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
                        if let Some(title) =
                            doc[0].split_once(" - ").map(|(_, title)| title.to_owned())
                        {
                            doc[0] = title;
                        } else {
                            doc.remove(0);
                        }
                    }
                    let count = m.get(5).map_or(Some(1), |c| {
                        let c = c.as_str();
                        number(c)
                            .and_then(|n| usize::try_from(n).ok())
                            .or_else(|| constants.get(c).copied())
                    });
                    Member {
                        name: m[4].to_owned(),
                        c_type: m[2].to_owned(),
                        offset,
                        count,
                        array: m.get(5).is_some(),
                        doc,
                        pointer: m.get(3).is_some(),
                    }
                })
                .collect();
            (r[2].to_owned(), members)
        })
        .collect()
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
            pointer: false,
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

    #[test]
    fn comments_are_options_and_declarations_are_types() {
        let src = "typedef struct {\n/** Offset 0x0048 - SPD Data Length\n 0x100:256 Bytes, 0x200:512 Bytes, 0x400:1024 Bytes\n**/\n UINT16 MemorySpdDataLen;\n/** Offset 0x004a\n 0: Initialize; <b>1: Skip</b>\n $EN_DIS\n**/\n UINT8 SkipMpInit;\n/** Offset 0x004b */\n UINT16 RcompTarget[5];\n} FSP_M_CONFIG;";
        let r = parse(src, "");
        let fields = &r["FSP_M_CONFIG"];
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
    }
}
