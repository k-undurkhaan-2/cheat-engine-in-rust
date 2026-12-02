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
