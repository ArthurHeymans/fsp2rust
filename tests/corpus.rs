//! Opt-in end-to-end verification against published Intel FSP checkouts.

use fsp2rust::{Kind, Options, components, find_bsf, find_header, generate, generate_legacy_bsf};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn firmware(root: &Path) -> Vec<PathBuf> {
    let files = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(files.status.success(), "git ls-files in {}", root.display());
    String::from_utf8(files.stdout)
        .unwrap()
        .split('\0')
        .filter_map(|s| {
            let file = Path::new(s);
            let name = file.file_name()?.to_str()?.to_ascii_lowercase();
            let is_firmware =
                name.ends_with(".fd") || (name.ends_with(".bin") && name.contains("fsp"));
            is_firmware.then(|| root.join(file))
        })
        .collect()
}

fn generate_case(image: &Path, work: &Path, unique: &mut BTreeMap<String, Vec<PathBuf>>) -> usize {
    let bytes = fs::read(image).unwrap();
    let cs = components(&bytes).unwrap_or_else(|e| panic!("{}: {e}", image.display()));
    let mut count = 0;
    for c in cs {
        let opts = Options::default();
        let parts = if let Some(header) = find_header(image, c.kind) {
            match generate(&c, &header, opts) {
                Ok(p) => vec![p],
                // Published PS ships the S header under Include/. Verify the P
                // and PS silicon defaults are identical before using P's header.
                Err(error)
                    if c.kind == Kind::Silicon
                        && image.ends_with("AlderLakePS/Fsp.fd")
                        && error.to_string().contains("header UPD extent") =>
                {
                    let ps = image.parent().unwrap();
                    let p = ps.with_file_name("AlderLakeP");
                    let p_image = fs::read(p.join("Fsp.fd")).unwrap();
                    let mate = components(&p_image)
                        .unwrap()
                        .into_iter()
                        .find(|c| c.kind == Kind::Silicon)
                        .unwrap();
                    assert_eq!(mate.image_id, c.image_id);
                    assert_eq!(mate.revision, c.revision);
                    assert_eq!(mate.defaults, c.defaults);
                    assert_eq!(
                        fs::read(p.join("Fsp.bsf")).unwrap(),
                        fs::read(ps.join("Fsp.bsf")).unwrap()
                    );
                    eprintln!(
                        "{}: rejected bundled FSP-S header ({error}); checked P header against identical P/PS defaults + BSF",
                        image.display()
                    );
                    vec![generate(&c, &p.join("Include/FspsUpd.h"), opts).unwrap()]
                }
                Err(e) => panic!("{} {:?}: {e}", image.display(), c.kind),
            }
        } else {
            assert_eq!(c.kind, Kind::Legacy, "{} missing header", image.display());
            generate_legacy_bsf(&c, &find_bsf(image).unwrap(), opts)
                .unwrap_or_else(|e| panic!("{}: {e}", image.display()))
        };
        for part in parts {
            if image.ends_with("AlderLakeS/Fsp.fd") && image.to_string_lossy().contains("/IoT/") {
                // Catch regressions where only the first supported comment shape emits flags.
                let expected = match c.kind {
                    Kind::Memory => &[
                        "FspmUpdPcdDebugInterfaceFlags",
                        "FspmUpdFirstDimmBitMask",
                        "FspmUpdPreBootDmaMask",
                    ][..],
                    Kind::Silicon => &[
                        "FspsUpdPchFivrExtV1p05RailEnabledStates",
                        "FspsUpdPchFivrExtVnnRailSxEnabledStates",
                    ][..],
                    Kind::TempRam => &["FsptUpdPcdDebugInterfaceFlags"][..],
                    _ => &[],
                };
                for name in expected {
                    assert!(
                        part.rust.contains(&format!("impl {name}:")),
                        "missing flag type {name}"
                    );
                }
                if c.kind == Kind::Memory {
                    assert!(
                        part.rust
                            .contains("pub ipu_lane_used: [FspmUpdIpuLaneUsed; 8],")
                    );
                    assert!(part.rust.contains("pub csi_speed: [FspmUpdCsiSpeed; 8],"));
                }
            }
            let index = if let Some(cases) = unique.get(&part.rust) {
                // The first default file in a group identifies the source module.
                cases[0].parent().unwrap().file_name().unwrap().to_owned()
            } else {
                unique.len().to_string().into()
            };
            let dir = work.join(index);
            fs::create_dir_all(&dir).unwrap();
            let cases = unique.entry(part.rust).or_default();
            let defaults = dir.join(format!("default{}.bin", cases.len()));
            fs::write(
                &defaults,
                &bytes[part.defaults_offset..part.defaults_offset + part.defaults_len],
            )
            .unwrap();
            fs::write(dir.join("record"), c.kind.rust_record()).unwrap();
            cases.push(defaults);
            count += 1;
        }
    }
    eprintln!(
        "PASS generation: {} ({count} configurations)",
        image.display()
    );
    count
}

fn check_compiled(work: &Path, unique: BTreeMap<String, Vec<PathBuf>>) {
    // Cargo already built our pinned dev dependency in this executable's deps folder.
    let exe = env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    let rlib = |prefix: &str| {
        fs::read_dir(deps)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy();
                name.starts_with(prefix) && name.ends_with(".rlib")
            })
            .max_by_key(|p| fs::metadata(p).unwrap().modified().unwrap())
            .unwrap()
    };
    let zerocopy = rlib("libzerocopy-");
    let bitflags = rlib("libbitflags-");
    let jobs: Vec<_> = unique.into_iter().map(|(rust, cases)| {
        let dir = cases[0].parent().unwrap().to_owned();
        let ty = fs::read_to_string(dir.join("record")).unwrap();
        let mut source = format!("#![no_std]\nextern crate std;\nmod upd {{\n{rust}\n}}\n#[test]\nfn real_defaults_roundtrip() {{\n");
        for path in cases {
            source.push_str(&format!("{{ let before = include_bytes!({path:?}); let mut bytes = std::vec::Vec::from(&before[..]);\nassert!(upd::{ty}::from_upd_bytes(&mut bytes).is_ok());\nassert!(upd::{ty}::read_defaults(&before[..]).is_ok());\nassert_eq!(&bytes[..], &before[..]);\n"));
            if rust.contains("pub struct FspmUpdPreBootDmaMask(u8);")
                && rust.contains("const IOMMU_DURING_BOOT = 1 << 0;")
                && rust.contains("const IOMMU_WHEN_TRANSFER_CONTROL_TO_OS = 1 << 1;")
            {
                source.push_str("let offset = core::mem::offset_of!(upd::FspmUpd, pre_boot_dma_mask);\n\
                    bytes[offset] = 0x82;\n\
                    let view = upd::FspmUpd::from_upd_bytes(&mut bytes).unwrap();\n\
                    view.pre_boot_dma_mask.insert(upd::FspmUpdPreBootDmaMask::IOMMU_DURING_BOOT);\n\
                    view.pre_boot_dma_mask.remove(upd::FspmUpdPreBootDmaMask::IOMMU_WHEN_TRANSFER_CONTROL_TO_OS);\n\
                    assert_eq!(bytes[offset], 0x81);\n\
                    assert_eq!(&bytes[..offset], &before[..offset]);\n\
                    assert_eq!(&bytes[offset + 1..], &before[offset + 1..]);\n");
            }
            if rust.contains("pub struct FspmUpdDisablePerCoreMask(u32);")
                && rust.contains("const CORE_7 = 1 << 7;")
                && rust.contains("pub disable_per_core_mask: FspmUpdDisablePerCoreMask,")
            {
                // Exercise a wide flag via an in-place method in the packed view.
                source.push_str("let offset = core::mem::offset_of!(upd::FspmUpd, disable_per_core_mask);\n\
                    bytes[offset..offset + 4].copy_from_slice(&0x80000000u32.to_le_bytes());\n\
                    let view = upd::FspmUpd::from_upd_bytes(&mut bytes).unwrap();\n\
                    view.disable_per_core_mask.insert(upd::FspmUpdDisablePerCoreMask::CORE_7);\n\
                    assert_eq!(&bytes[offset..offset + 4], &0x80000080u32.to_le_bytes());\n");
            }
            if rust.contains("pub ipu_lane_used: [FspmUpdIpuLaneUsed; 8],")
                && rust.contains("pub csi_speed: [FspmUpdCsiSpeed; 8],")
                && rust.contains("pub const BELOW2_POINT5_GBPS: Self = Self(0x4);")
            {
                source.push_str("let mut csi_bytes = std::vec::Vec::from(&before[..]);\n\
                    let lanes = core::mem::offset_of!(upd::FspmUpd, ipu_lane_used);\n\
                    let speed = core::mem::offset_of!(upd::FspmUpd, csi_speed);\n\
                    let view = upd::FspmUpd::from_upd_bytes(&mut csi_bytes).unwrap();\n\
                    view.ipu_lane_used[1] = upd::FspmUpdIpuLaneUsed::X4;\n\
                    view.csi_speed[1] = upd::FspmUpdCsiSpeed::BELOW2_POINT5_GBPS;\n\
                    let mut expected = std::vec::Vec::from(&before[..]);\n\
                    expected[lanes + 1] = 4; expected[speed + 1] = 4;\n\
                    assert_eq!(csi_bytes, expected);\n\
                    let dq = core::mem::offset_of!(upd::FspmUpd, dq_pins_interleaved);\n\
                    csi_bytes[dq] = 0xff;\n\
                    assert_eq!(upd::FspmUpd::from_upd_bytes(&mut csi_bytes).err(), Some(upd::UpdError::InvalidField { name: \"dq_pins_interleaved\", offset: dq, value: 0xff }));\n");
            }
            source.push_str(&format!("bytes[0] ^= 0xff; assert_eq!(upd::{ty}::from_upd_bytes(&mut bytes).err(), Some(upd::UpdError::BadSignature)); }}\n"));
        }
        source.push_str("}\n");
        fs::write(dir.join("src.rs"), source).unwrap();
        dir
    }).collect();
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let workers = env::var("FSP_CORPUS_JOBS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(4)
        .max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let errors = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(jobs.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(dir) = jobs.get(i) else {
                        break;
                    };
                    let bin = dir.join("run");
                    let compiled = Command::new(&rustc)
                        .args(["--edition=2024", "--test", "-A", "warnings", "-L"])
                        .arg(format!("dependency={}", deps.display()))
                        .arg("--extern")
                        .arg(format!("zerocopy={}", zerocopy.display()))
                        .arg("--extern")
                        .arg(format!("bitflags={}", bitflags.display()))
                        .arg("-o")
                        .arg(&bin)
                        .arg(dir.join("src.rs"))
                        .output()
                        .unwrap();
                    if !compiled.status.success() {
                        errors.lock().unwrap().push(format!(
                            "{}: {}",
                            dir.display(),
                            String::from_utf8_lossy(&compiled.stderr)
                        ));
                        continue;
                    }
                    let check = Command::new(bin).output().unwrap();
                    if !check.status.success() {
                        errors.lock().unwrap().push(format!(
                            "{}: {}",
                            dir.display(),
                            String::from_utf8_lossy(&check.stdout)
                        ));
                    }
                    eprintln!("Compiled and checked layout {}/{}", i + 1, jobs.len());
                }
            });
        }
    });
    let errors = errors.into_inner().unwrap();
    assert!(
        errors.is_empty(),
        "{}\nCorpus artifacts: {}",
        errors.join("\n"),
        work.display()
    );
    eprintln!(
        "Compiled and round-tripped {} distinct Rust layouts.",
        jobs.len()
    );
}

#[test]
#[ignore = "needs public FSP checkouts; set FSP_CORPUS_ROOTS"]
fn intel_public_fsp() {
    let roots = env::var_os("FSP_CORPUS_ROOTS")
        .expect("set FSP_CORPUS_ROOTS to a PATH-style list of git checkouts");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let work = env::temp_dir().join(format!("fsp2rust-test-{}-{nonce}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let paths: Vec<_> = env::split_paths(&roots)
        .flat_map(|p| firmware(&p))
        .collect();
    assert!(!paths.is_empty(), "no public FSP binaries found");
    let mut unique = BTreeMap::new();
    let total: usize = paths
        .iter()
        .map(|p| generate_case(p, &work, &mut unique))
        .sum();
    eprintln!(
        "Generated {total} configurations from {} binaries ({} distinct Rust layouts).",
        paths.len(),
        unique.len()
    );
    if env::var_os("FSP_CORPUS_GENERATE_ONLY").is_none() {
        check_compiled(&work, unique);
    }
    fs::remove_dir_all(&work).unwrap();
}
