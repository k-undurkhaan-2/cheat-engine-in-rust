# Native assembler sources

These source snapshots are unmodified upstream archives, statically compiled at build time.
No download, compiler discovery, JIT allocation, or external assembler is used at runtime.

| Library | Repository | Commit | License |
| --- | --- | --- | --- |
| AsmTK | https://github.com/asmjit/asmtk | `1261a46fabb0b353be1f52ff77b0245aa9c170f4` | Zlib; `asmtk/LICENSE.md` |
| AsmJit | https://github.com/asmjit/asmjit | `c5e044a02494a0f01c2399940b7cd50e59880d67` | Zlib; `asmjit/LICENSE.md` |

Build requirements: MSVC C++ toolchain and CMake 3.31 or newer.
`crates/ce-aa/native` is CER's C interface; upstream source and notices remain intact.
The native build uses C++20 and adapts a build-directory copy of AsmTK for the pinned
AsmJit API: `Support` becomes `axl`; removed MPX registers and HLE prefixes are rejected.
No upstream snapshot is modified, and no alternative revision is downloaded.

## Rust instruction relocation

`iced-x86 = 1.22.0` is fetched through the locked Cargo dependency graph and
statically linked with only `std`, `decoder`, `encoder`, and `instr_info` enabled.
Its crate records upstream revision `cae65b1e90451f22c65f580d4acc752c8a486754`.
The unchanged MIT notice in `licenses/iced-x86-LICENSE.txt` comes from
<https://github.com/icedland/iced/blob/v1.22.0/LICENSE.txt>.
`lazy_static 1.5.1` is its locked transitive dependency; its MIT and Apache-2.0
notices are retained alongside that notice. No decoder DLL is required at runtime.
