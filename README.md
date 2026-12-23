# fsp2rust

`fsp2rust` is a standalone host-side CLI tool that generates `no_std` Rust bindings for Intel FSP (Firmware Support Package) UPD (Updatable Product Data) configuration structures.

Given an FSP binary (`Fsp.fd` / `Fsp.bin`) and its matching Intel C headers (`Fsp*Upd.h`), `fsp2rust` produces packed [`zerocopy`](https://crates.io/crates/zerocopy) structs you can overlay directly onto a writable copy of the blob's default UPD bytes—with no C compiler, Clang, or EDK2 checkout required.

## What it generates

Instead of raw byte offsets or untyped integer dumps, `fsp2rust` turns Intel's UPD declarations and header comments into idiomatic Rust types:

- **Booleans (`bool` / `[bool; N]`)** for 1-byte enable/disable options (`$EN_DIS`, `0: Disable, 1: Enable`).
- **Open typed newtypes (`pub struct Foo(pub u*)` with named `pub const`s, and arrays `[Foo; N]`)** for documented choice lists, so callers get typed constants without locking out undocumented or SKU-specific raw values.
- **Closed enums (`#[repr(u*)]`)** for standardized UEFI PI fields such as `ArchBootMode` in `FSPM_ARCH_UPD` / `FSPM_ARCH2_UPD`.
- **Typed bitmasks ([`bitflags`](https://crates.io/crates/bitflags))** for documented `BITn` masks, preserving any undocumented or reserved bits on update.
- **Table entries** for the structs that pointer fields refer to (for example the IIO bifurcation table), as plain data the bootloader fills in.
- **Fixed-width integers** for numeric and address fields, and private `_opaque_*` byte arrays for reserved/padding regions.
- **FSP identity metadata & validation**: emits `IMAGE_ID`, `IMAGE_REVISION`, `EXTENDED_IMAGE_REVISION`, `SPEC_VERSION`, `X64`, `SIGNATURE`, and `SIZE`, with structured `UpdError` diagnostics and `from_fsp_header` / `read_defaults` constructors.
- **Documentation & layout checks**: original Intel comments are kept as Rust doc comments, alongside Rust `size_of`/`offset_of!` self-checks and optional `--emit-c-check` C `_Static_assert` verification against Intel's headers.

> Choice and flag typing is inferred from Intel's header comments; review the generated diff when updating to a new FSP release.

### Example

Generated modules require `zerocopy` 0.8 (with `derive`), plus `bitflags` 2 (`default-features = false`) when the module contains typed flag fields:

```rust,ignore
use fspm_upd::{
    FspmUpd, FspmUpdArchBootMode, FspmUpdIpuLaneUsed,
    FspmUpdMemorySpdDataLen, FspmUpdPreBootDmaMask,
};

// `scratch` holds a writable copy of the exact FSP binary's default UPD bytes.
let upd = FspmUpd::from_upd_bytes(&mut scratch).expect("matching FSP-M defaults");

upd.arch_boot_mode = FspmUpdArchBootMode::FullConfiguration;
upd.memory_spd_data_len = FspmUpdMemorySpdDataLen::BYTES512;
upd.dq_pins_interleaved = true;
upd.pre_boot_dma_mask |= FspmUpdPreBootDmaMask::IOMMU_DURING_BOOT;
upd.ipu_lane_used[1] = FspmUpdIpuLaneUsed::X4;
```

## Installation

Requires Rust 1.85 or newer:

```sh
cargo install --locked --git https://github.com/ArthurHeymans/fsp2rust
```

Or run directly from a checkout with `cargo run --`.

## Usage

### Inspect an FSP binary

List the FSP components, signatures, revisions, configuration offsets, sizes, and architecture (`ia32` / `x64`):

```sh
fsp2rust inspect /path/to/intel/FSP/AlderLakeFspBinPkg/IoT/AlderLakeS/Fsp.fd
```

### Generate Rust UPD modules

```sh
fsp2rust generate /path/to/intel/FSP/AlderLakeFspBinPkg/IoT/AlderLakeS/Fsp.fd \
  --out ./generated --component m
```

`fsp2rust` automatically locates the matching `Include/` directory next to the binary (or alongside `FspBin/`), and falls back to `.bsf` files for legacy FSP packages without C headers. Standard output is a tab-separated manifest (`file`, `struct`, `defaults_offset`, `defaults_len`, `fields`, `enums`); warnings are printed to standard error.

| Flag | Description |
| --- | --- |
| `--out DIR` | Output directory for generated `.rs` (and optional `.c`) files (required). |
| `--headers DIR` | Override automatic header discovery with an explicit include directory. |
| `--component <t\|m\|s\|i\|o\|legacy>` | Generate a single FSP component instead of all supported regions in the image. |
| `--raw` | Emit plain integer fields instead of `bool`, enums, and bitflags. |
| `--emit-c-check` | Also emit a `.c` file with `_Static_assert` checks against Intel's C headers. |
| `--bsf FILE` | Force BSF-only generation for legacy FSP images. |

## Verification & safety

- **Binary-checked layout**: `fsp2rust` verifies that the parsed header extent matches the binary's `CfgRegionSize`, checks the UPD signature, and records the image's `IMAGE_ID`, `IMAGE_REVISION`, `EXTENDED_IMAGE_REVISION`, and pointer width (`X64`).
- **Validated borrowing & owned reads**: `from_upd_bytes(&mut [u8])`, `from_fsp_header(...)`, and `read_defaults(&[u8])` return `Result<_, UpdError>` reporting signature, size, image identity, or exact invalid field name/offset/value. Always start from the binary's real default UPD bytes rather than zero-initializing.
- **Packed & little-endian**: Generated views are `#[repr(C, packed)]` and require a little-endian target. Read and write multi-byte fields by value rather than taking references to them.
- **Independent C ABI cross-check**: Rust's `size_of`/`offset_of!` assertions only verify internal consistency with what `fsp2rust` emitted. Pass `--emit-c-check` to generate C `_Static_assert` checks against Intel's actual C headers and EDK2:

  ```sh
  cc -m32 -ffreestanding -fshort-wchar -fsyntax-only \
    -I "$SKU/Include" -I "$EDK2/MdePkg/Include" \
    -I "$EDK2/MdePkg/Include/Ia32" -I "$EDK2/IntelFsp2Pkg/Include" \
    ./generated/fspm_upd.c
  ```

## Testing

Run the unit tests:

```sh
cargo test
```

To run the opt-in corpus test against local `intel/FSP` git checkouts (which generates, compiles as `no_std`, and round-trips the real default UPDs from every tracked FSP binary; tested against the revisions in [`tests/corpus-revisions.tsv`](tests/corpus-revisions.tsv)):

```sh
FSP_CORPUS_ROOTS=/path/to/FSP-master:/path/to/FSP-legacy \
  FSP_CORPUS_JOBS=8 cargo test --test corpus -- --ignored --nocapture
```
