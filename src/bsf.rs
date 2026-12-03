//! The useful, deliberately small subset of Intel's BSF syntax: byte layouts
//! and explicit Combo/List options. No inference of C type from blob defaults.

use crate::{Error, Result, header::number};
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

static FIND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^Find\s+\"([^\"]+)\"\s*$"#).unwrap());
static BYTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(Skip|\$\S+)\s+(\d+)\s+(bits|bytes)\b").unwrap());
static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^Combo\s+\$(\w+)\s*,\s*\"[^\"]*\"\s*,\s*&(\w+)"#).unwrap());
static CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)^Selection\s+(0x[0-9a-f]+|[0-9]+)\s*,\s*\"([^\"]+)\""#).unwrap()
});

#[derive(Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub key: String,
    pub offset: usize,
    pub width: usize,
}

#[derive(Debug)]
pub(crate) struct Region {
    pub signature: [u8; 8],
    pub size: usize,
    pub entries: Vec<Entry>,
}

pub(crate) struct Bsf {
    pub regions: Vec<Region>,
    combos: BTreeMap<String, String>,
    lists: BTreeMap<String, Vec<(u64, String)>>,
}

impl Bsf {
    pub fn choices(&self, key: &str) -> &[(u64, String)] {
        self.combos
            .get(key)
            .and_then(|list| self.lists.get(list))
            .map_or(&[], Vec::as_slice)
    }
}

pub(crate) fn parse(text: &str) -> Result<Bsf> {
    let mut bsf = Bsf {
        regions: Vec::new(),
        combos: BTreeMap::new(),
        lists: BTreeMap::new(),
    };
    let mut in_struct = false;
    let mut next = 0usize;
    let mut list = None;
    for line in text.lines().map(str::trim) {
        if line.eq_ignore_ascii_case("StructDef") {
            in_struct = true;
            continue;
        }
        if line.eq_ignore_ascii_case("EndStruct") {
            in_struct = false;
            continue;
        }
        if in_struct {
            if let Some(sig) = FIND.captures(line) {
                let signature = sig[1]
                    .as_bytes()
                    .try_into()
                    .map_err(|_| Error::new(format!("unsupported BSF anchor {line}")))?;
                next = 64;
                bsf.regions.push(Region {
                    signature,
                    size: 8,
                    entries: Vec::new(),
                });
            } else if let Some(item) = BYTES.captures(line) {
                let r = bsf
                    .regions
                    .last_mut()
                    .ok_or_else(|| Error::new("BSF field before Find"))?;
                let count = item[2]
                    .parse::<usize>()
                    .map_err(|_| Error::new("invalid BSF field length"))?;
                let bytes = item[3].eq_ignore_ascii_case("bytes");
                let width = if bytes {
                    count
                        .checked_mul(8)
                        .ok_or_else(|| Error::new("BSF length overflow"))?
                } else {
                    count
                };
                if bytes && next % 8 == 0 && count != 0 {
                    if let Some(key) = item[1].strip_prefix('$') {
                        let name = key.split_once('_').map_or(key, |(_, name)| name);
                        r.entries.push(Entry {
                            name: name.into(),
                            key: key.into(),
                            offset: next / 8,
                            width: count,
                        });
                    }
                }
                next = next
                    .checked_add(width)
                    .ok_or_else(|| Error::new("BSF offset overflow"))?;
                r.size = next.div_ceil(8);
            }
        } else if let Some(key) = line.strip_prefix("List &") {
            list = Some(bsf.lists.entry(key.trim().to_owned()).or_default());
        } else if line.eq_ignore_ascii_case("EndList") {
            list = None;
        } else if let Some(entries) = list.as_deref_mut() {
            if let Some(choice) = CHOICE.captures(line) {
                if let Some(value) = number(&choice[1]) {
                    entries.push((value, choice[2].into()));
                }
            }
        } else if let Some(item) = ITEM.captures(line) {
            bsf.combos.insert(item[1].into(), item[2].into());
        }
    }
    Ok(bsf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_offsets_and_combos() {
        let t = "StructDef\nFind \"LEGACYUP\"\nSkip 7 bits\nSkip 1 bits\n$space_Test 2 bytes $_DEFAULT_ = 0\nEndStruct\nList &Choice\nSelection 0, \"Off\"\nSelection 1, \"On\"\nEndList\nCombo $space_Test, \"Test\", &Choice,\n";
        let b = parse(t).unwrap();
        assert_eq!(b.regions[0].entries[0].offset, 9);
        assert_eq!(b.regions[0].size, 11);
        assert_eq!(b.choices("space_Test")[1], (1, "On".into()));
    }
}
