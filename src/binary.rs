//! Locate FSP UPD defaults without executing or modifying the image.

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    Legacy,
    TempRam,
    Memory,
    Silicon,
    Smm,
    Other,
}

impl Kind {
    pub(crate) fn component(n: u16) -> Option<Self> {
        Some(match n {
            1 => Self::TempRam,
            2 => Self::Memory,
            3 => Self::Silicon,
            4 => Self::Smm,
            8 => Self::Other,
            _ => return None,
        })
    }

    pub fn from_number(n: u16) -> Option<Self> {
        if n == 0 {
            Some(Self::Legacy)
        } else {
            Self::component(n)
        }
    }

    pub fn number(self) -> u16 {
        match self {
            Self::Legacy => 0,
            Self::TempRam => 1,
            Self::Memory => 2,
            Self::Silicon => 3,
            Self::Smm => 4,
            Self::Other => 8,
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Legacy => "FspUpdVpd.h",
            Self::TempRam => "FsptUpd.h",
            Self::Memory => "FspmUpd.h",
            Self::Silicon => "FspsUpd.h",
            Self::Smm => "FspiUpd.h",
            Self::Other => "FspoUpd.h",
        }
    }

    pub(crate) fn c_record(self) -> &'static str {
        match self {
            Self::Legacy => "UPD_DATA_REGION",
            Self::TempRam => "FSPT_UPD",
            Self::Memory => "FSPM_UPD",
            Self::Silicon => "FSPS_UPD",
            Self::Smm => "FSPI_UPD",
            Self::Other => "FSPO_UPD",
        }
    }

    pub fn rust_record(self) -> &'static str {
        match self {
            Self::Legacy => "LegacyUpd",
            Self::TempRam => "FsptUpd",
            Self::Memory => "FspmUpd",
            Self::Silicon => "FspsUpd",
            Self::Smm => "FspiUpd",
            Self::Other => "FspoUpd",
        }
    }
}

#[derive(Debug)]
pub struct Component<'a> {
    pub kind: Kind,
    pub image_id: [u8; 8],
    pub revision: u32,
    pub extended_revision: u16,
    pub spec: u8,
    pub x64: bool,
    pub component_offset: usize,
    pub cfg_offset: usize,
    pub defaults: &'a [u8],
    pub(crate) image: &'a [u8],
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(i..i.checked_add(2)?)?.try_into().ok()?,
    ))
}

pub(crate) fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(i..i.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn align(n: usize, a: usize) -> Option<usize> {
    Some(n.checked_add(a - 1)? & !(a - 1))
}

// A volume's first file/section carries FSPH; the location need not be 0x94.
fn info(fv: &[u8]) -> Option<&[u8]> {
    let extension = usize::from(u16_at(fv, 0x34)?);
    let end = if extension != 0 {
        extension.checked_add(u32_at(fv, extension.checked_add(16)?)? as usize)?
    } else {
        usize::from(u16_at(fv, 0x30)?)
    };
    if end < 56 {
        return None;
    }
    let file = fv.get(align(end, 8)?..)?;
    let file_size = u32_at(file, 20)? & 0x00ff_ffff;
    let (header, size) = if file_size == 0x00ff_ffff && file[19] & 1 != 0 {
        (
            32,
            usize::try_from(u64::from_le_bytes(file.get(24..32)?.try_into().ok()?)).ok()?,
        )
    } else {
        (24, file_size as usize)
    };
    let section = file.get(header..size)?;
    let raw = u32_at(section, 0)?;
    if raw >> 24 != 0x19 {
        return None;
    }
    let n = (raw & 0x00ff_ffff) as usize;
    let payload = if n == 0x00ff_ffff {
        section.get(8..u32_at(section, 4)? as usize)?
    } else {
        section.get(4..n)?
    };
    if !payload.starts_with(b"FSPH") {
        return None;
    }
    let len = u32_at(payload, 4)? as usize;
    payload.get(..len).filter(|p| p.len() >= 0x2c)
}

pub fn components(image: &[u8]) -> Result<Vec<Component<'_>>> {
    let mut at = 0;
    let mut out = Vec::new();
    // Skip continuation volumes using ImageSize once a component is found.
    while let Some(tail) = image.get(at..) {
        if tail.len() < 56 || tail.get(0x28..0x2c) != Some(b"_FVH") {
            break;
        }
        let len = usize::try_from(u64::from_le_bytes(tail[0x20..0x28].try_into().unwrap()))
            .map_err(|_| Error::new("FV length exceeds host address space"))?;
        let fv = tail
            .get(..len)
            .filter(|v| v.len() >= 56)
            .ok_or_else(|| Error::new(format!("invalid FV length at {at:#x}")))?;
        let mut advance = len;
        if let Some(h) = info(fv) {
            let spec = h[0xa];
            let size = u32_at(h, 0x18).unwrap() as usize;
            if size < len || size > tail.len() {
                return Err(Error::new(format!("invalid FSP ImageSize at {at:#x}")));
            }
            advance = size;
            let attributes = u16_at(h, 0x20).unwrap();
            let kind = if spec < 0x20 {
                Some(Kind::Legacy)
            } else {
                Kind::component(u16_at(h, 0x22).unwrap() >> 12)
            };
            let offset = u32_at(h, 0x24).unwrap() as usize;
            let length = u32_at(h, 0x28).unwrap() as usize;
            if let Some(kind) = kind.filter(|_| length != 0) {
                let end = offset.checked_add(length).filter(|&e| e <= size);
                let defaults = end.and_then(|e| tail.get(offset..e));
                // Some FSP 2.4 FSP-O images deliberately advertise sentinel CfgRegion fields.
                if kind != Kind::Other || defaults.is_some() {
                    let defaults = defaults.ok_or_else(|| {
                        Error::new(format!("invalid {kind:?} CfgRegion at {at:#x}"))
                    })?;
                    let extended_revision = if h[0xb] >= 6 && h.len() >= 0x4e {
                        u16_at(h, 0x4c).unwrap()
                    } else {
                        0
                    };
                    out.push(Component {
                        kind,
                        image_id: h[0x10..0x18].try_into().unwrap(),
                        revision: u32_at(h, 0xc).unwrap(),
                        extended_revision,
                        spec,
                        x64: attributes & 4 != 0 && h[0xb] >= 7,
                        component_offset: at,
                        cfg_offset: at + offset,
                        defaults,
                        image: &tail[..size],
                    });
                }
            }
        }
        at += advance;
    }
    if out.is_empty() {
        return Err(Error::new("no FSP UPD configuration regions found"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_configuration_extraction() {
        let mut image = [0u8; 512];
        image[0x20..0x28].copy_from_slice(&512u64.to_le_bytes());
        image[0x28..0x2c].copy_from_slice(b"_FVH");
        image[0x30] = 0x48;
        image[0x5c] = 0x60; // file size
        image[0x60] = 0x34; // RAW section size
        image[0x63] = 0x19;
        let h = &mut image[0x64..0x94];
        h[..4].copy_from_slice(b"FSPH");
        h[4] = 0x30;
        h[0xa] = 0x24;
        h[0x18..0x1c].copy_from_slice(&512u32.to_le_bytes());
        h[0x23] = 0x20;
        h[0x24..0x28].copy_from_slice(&0x100u32.to_le_bytes());
        h[0x28] = 8;
        image[0x100..0x108].copy_from_slice(b"TESTUPDM");
        assert_eq!(components(&image).unwrap()[0].defaults, b"TESTUPDM");
        image[0x64 + 0x29] = 2;
        assert!(components(&image).is_err());
        assert!(components(&image[..100]).is_err());
    }
}
