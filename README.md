# fsp2rust

A standalone host-side Rust tool that generates `no_std` [`zerocopy`](https://crates.io/crates/zerocopy) views of published Intel FSP UPDs. Documented choices can become **actual Rust enum fields**, and explicit single-bit masks can become **typed flags**. Callers use ordinary field assignment and flag operations, not byte offsets or a serializer.

## Install from GitHub

```sh
cargo install --locked --git https://github.com/ArthurHeymans/fsp2rust
```

Rust 1.85 or newer is required. The installer builds the host tool only; it does not fetch or bundle any FSP binaries. To run from a source checkout, use `cargo run --` in place of `fsp2rust`.

## Generate a view

```sh
fsp2rust inspect /path/to/intel/FSP/AlderLakeFspBinPkg/IoT/AlderLakeS/Fsp.fd
fsp2rust generate /path/to/intel/FSP/AlderLakeFspBinPkg/IoT/AlderLakeS/Fsp.fd \
  --out /tmp/alders-upd --component m --emit-c-check
```

The generator discovers `Include/` beside the image (or alongside `FspBin/`). `--headers` explicitly selects another matching directory. `--component` selects `t`, `m`, `s`, `i`, `o`, or `legacy`; omit it to generate all supported configuration regions in the image. `--raw` leaves choices and masks as integers. `--bsf FILE` selects legacy BSF-only generation, which is also the fallback when the legacy package has no C headers. Standard output is a tab-separated manifest: generated filename, Rust record name, image file offset and length of the default bytes, and the number of fields and enums. Warnings are on standard error.

Use the output as a Rust module with `zerocopy` 0.8 and its `derive` feature, plus `bitflags` 2 (`default-features = false`) for modules with typed flags:

```rust,ignore
use fspm_upd::{FspmUpd, FspmUpdDqPinsInterleaved, FspmUpdMemorySpdDataLen, FspmUpdPreBootDmaMask};

// scratch already holds a writable copy of the exact blob's entire default UPD.
let upd = FspmUpd::from_upd_bytes(&mut scratch[..]).expect("matching FSP-M defaults");
upd.memory_spd_data_len = FspmUpdMemorySpdDataLen::Bytes512;
upd.dq_pins_interleaved = FspmUpdDqPinsInterleaved::Enabled;
upd.pre_boot_dma_mask |= FspmUpdPreBootDmaMask::IOMMU_DURING_BOOT;
upd.csi_speed[1] = fspm_upd::FspmUpdCsiSpeed::Below2Point5Gbps;
upd.ipu_lane_used[1] = fspm_upd::FspmUpdIpuLaneUsed::X4;
```

An array with a documented choice list can become `[Enum; N]`. When the comment explicitly describes per-element choices and the pinned image also contains undocumented values, those observed values can get neutral `Undocumented0x…` variants. For example, Alder Lake-S `IpuLaneUsed` defaults contain `0x00` in two slots, but Intel doesn't list its meaning. No other unknown value is accepted by the checked view.

Flag names come from explicit lists in the headers, such as `BITn: label`, `BITn-label`, or `[BITn] - label`, including lists split over lines. Named single bits are emitted; reserved bits or ranges are left unnamed, and the generator doesn't infer names from the storage width or turn multi-bit selectors into flags. Updating a named flag with `insert`, `remove`, or `|=` preserves bits the headers don't name.

The example shows the syntax, not sufficient UPDs for a particular board. Use the actual blob defaults; do not zero-initialize a fresh UPD. Opaque bytes stay intact. The packed view checks the signature, exact slice length, and known enum encodings before borrowing the struct. Access wider fields by **value**, not by reference. Generated views require a little-endian target. The caller still owns FSP ABI concerns such as alignment at the call boundary, IA-32 addressability, and board-specific invariants across fields.

## Sources and validation

- The tool finds FSP information headers in firmware volumes and uses their configuration regions for sizes and defaults. It never runs or modifies vendor code.
- It reads Intel's generated C declarations for field widths and array shape. It uses their offset annotations and recognizes simple explicit choices (`0: Disable, 1: Enable`, multi-line lists) and `$EN_DIS`. It retains the header comments as Rust docs. Choices must fit the declared type and represent the pinned defaults; see the per-element array exception above. Comments are not a complete contract, so review enum labels and field interactions for production use.
- It recognizes the standardized FSP-M architecture prefixes separately from the SKU-specific fields. Unknown types and areas without a usable declaration stay opaque. The legacy BSF fallback retains fields as byte arrays when the setting file does not establish an integer or choice encoding.
- Every generated Rust struct asserts its complete size and the offsets of emitted fields. `--emit-c-check` additionally emits a C file that checks the same size, offsets and widths independently against the vendor declarations. Example for Alder Lake-S, with the appropriate EDK2 header snapshot:

  ```sh
  cc -m32 -ffreestanding -fshort-wchar -fsyntax-only \
    -I "$SKU/Include" -I "$EDK2/MdePkg/Include" \
    -I "$EDK2/MdePkg/Include/Ia32" -I "$EDK2/IntelFsp2Pkg/Include" \
    /tmp/alders-upd/fspm_upd.c
  ```

The Rust generator does not run Clang/GCC and does not need EDK2 headers. The **optional independent C check** generally needs EDK2 and uses the target ABI. The generator is intentionally not a general C parser, not a hardware validation tool, and not an FSP loader.

## Corpus test

```sh
cargo test
FSP_CORPUS_ROOTS=/path/to/FSP-master:/path/to/FSP-legacy \
  FSP_CORPUS_JOBS=8 cargo test --test corpus -- --ignored --nocapture
```

The test scans tracked `.fd` files and FSP `.bin` files in the supplied git checkouts. It builds each distinct generated layout as `no_std` Rust and validates the real defaults from each binary, including preservation on round-trip and rejection of an invalid signature. Use `FSP_CORPUS_GENERATE_ONLY=1` for the faster import-only pass. No vendor binaries are stored in this repository.

Current public `intel/FSP` `master`, plus `legacy` and all named release branches at the [recorded revisions](tests/corpus-revisions.tsv), yields **64 binaries / 160 configuration records / 102 distinct generated Rust layouts** (including repeated releases across branches). This counts published images, not disjoint boards or runtime boot tests. Components with no exposed UPD are not views; Panther Lake and Wildcat Lake have FSP-O entries with sentinel configuration offsets/sizes, not usable UPDs. The test intentionally rejects Alder Lake-PS's bundled FSP-S header: it describes `0x1108` bytes, while the binary has `0x1110`. For that case only, the corpus test verifies the revision, complete FSP-S defaults and BSF against Alder Lake-P, then uses the P header explicitly. At the CLI, select `--component s --headers /path/to/AlderLakeP/Include` to do that explicitly with this release.
