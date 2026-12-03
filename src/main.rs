use fsp2rust::{Kind, Options, components, find_bsf, find_header, generate, generate_legacy_bsf};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

const USAGE: &str = "Usage:\n  fsp2rust inspect IMAGE\n  fsp2rust generate IMAGE --out DIR [--headers DIR] [--component t|m|s|i|o|legacy]\n                                 [--raw] [--emit-c-check] [--bsf FILE]\n\n--headers overrides discovery of the image's matching vendor headers.\n--raw emits integer fields instead of checked enums or typed flags.\n--emit-c-check emits C static assertions for layouts generated from headers.\n--bsf explicitly selects BSF-only generation for legacy images.\n";

fn file_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Legacy => "legacy_upd.rs",
        Kind::TempRam => "fspt_upd.rs",
        Kind::Memory => "fspm_upd.rs",
        Kind::Silicon => "fsps_upd.rs",
        Kind::Smm => "fspi_upd.rs",
        Kind::Other => "fspo_upd.rs",
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let Some(command) = args.next() else {
        return Err(USAGE.into());
    };
    if command == "-h" || command == "--help" {
        print!("{USAGE}");
        return Ok(());
    }
    let image = PathBuf::from(args.next().ok_or(USAGE)?);
    let bytes = fs::read(&image)?;
    let components = components(&bytes)?;
    if command == "inspect" {
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        for c in components {
            println!(
                "{:?}\t{}\t{:#x}\t{:#x}\t{:#x}\t{:#x}\t{}",
                c.kind,
                String::from_utf8_lossy(&c.image_id),
                c.revision,
                c.spec,
                c.cfg_offset,
                c.defaults.len(),
                if c.x64 { "x64" } else { "ia32" }
            );
        }
        return Ok(());
    }
    if command != "generate" {
        return Err(USAGE.into());
    }
    let mut out = None;
    let mut header_dir = None;
    let mut options = Options::default();
    let mut only = None;
    let mut bsf = None;
    let mut c_checks = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--out") => out = Some(PathBuf::from(args.next().ok_or("missing --out path")?)),
            Some("--headers") => {
                header_dir = Some(PathBuf::from(args.next().ok_or("missing --headers path")?))
            }
            Some("--raw") => options.raw = true,
            Some("--emit-c-check") => c_checks = true,
            Some("--bsf") => bsf = Some(PathBuf::from(args.next().ok_or("missing --bsf path")?)),
            Some("--component") => {
                only = Some(match args.next().as_deref().and_then(|a| a.to_str()) {
                    Some("legacy") => Kind::Legacy,
                    Some("t") => Kind::TempRam,
                    Some("m") => Kind::Memory,
                    Some("s") => Kind::Silicon,
                    Some("i") => Kind::Smm,
                    Some("o") => Kind::Other,
                    _ => return Err("invalid --component".into()),
                })
            }
            _ => return Err(USAGE.into()),
        }
    }
    let out = out.as_deref().ok_or("--out is required")?;
    let mut pending = Vec::new();
    for c in components
        .iter()
        .filter(|c| only.is_none_or(|k| c.kind == k))
    {
        let header = header_dir
            .as_deref()
            .map(|p: &Path| p.join(c.kind.header()))
            .or_else(|| find_header(&image, c.kind));
        if c.kind == Kind::Legacy && (bsf.is_some() || header.is_none()) {
            let bsf = bsf
                .clone()
                .or_else(|| find_bsf(&image))
                .ok_or("missing legacy header and BSF")?;
            for (idx, generated) in generate_legacy_bsf(c, &bsf, options)?
                .into_iter()
                .enumerate()
            {
                pending.push((c.kind, format!("legacy_{idx}_upd.rs"), generated));
            }
        } else {
            let header = header.ok_or_else(|| format!("missing {}", c.kind.header()))?;
            let generated =
                generate(c, &header, options).map_err(|e| format!("{:?}: {e}", c.kind))?;
            pending.push((c.kind, file_name(c.kind).to_owned(), generated));
        }
    }
    if pending.is_empty() {
        return Err("selected component not in image".into());
    }
    fs::create_dir_all(out)?;
    for (kind, name, generated) in pending {
        fs::write(out.join(&name), generated.rust)?;
        if c_checks {
            if let Some(check) = generated.c_check {
                fs::write(out.join(&name).with_extension("c"), check)?;
            }
        }
        println!(
            "{name}\t{}\t{}\t{}\t{}\t{}",
            kind.rust_record(),
            generated.defaults_offset,
            generated.defaults_len,
            generated.fields,
            generated.enums
        );
        for warning in generated.warnings {
            eprintln!("{name}: {warning}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fsp2rust: {error}");
            ExitCode::FAILURE
        }
    }
}
