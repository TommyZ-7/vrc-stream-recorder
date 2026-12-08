# Vendored Spout2 SDK (DirectX subset)

This directory contains the minimal Spout2 SDK subset needed to build a
Direct3D 11 Spout sender/receiver. It is vendored so builds never fetch from
the network.

- Upstream: <https://github.com/leadedge/Spout2>
- Tag: `2.007h`
- Commit: `7d32b056f9e00174aeae80e722854ccaffcb2e5a`
- Vendored on: 2026-12-09
- License: BSD 2-Clause. See [`LICENSE`](LICENSE); copyright (c) 2020,
  Lynn Jarvis.

## Vendored files

The upstream directory layout is preserved so the SDK's relative includes keep
working without editing the headers:

```text
SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.h
SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.cpp
SPOUTSDK/SpoutGL/SpoutCommon.h
SPOUTSDK/SpoutGL/SpoutSharedMemory.h
SPOUTSDK/SpoutGL/SpoutSharedMemory.cpp
SPOUTSDK/SpoutGL/SpoutSenderNames.h
SPOUTSDK/SpoutGL/SpoutSenderNames.cpp
SPOUTSDK/SpoutGL/SpoutDirectX.h
SPOUTSDK/SpoutGL/SpoutDirectX.cpp
SPOUTSDK/SpoutGL/SpoutFrameCount.h
SPOUTSDK/SpoutGL/SpoutFrameCount.cpp
SPOUTSDK/SpoutGL/SpoutCopy.h
SPOUTSDK/SpoutGL/SpoutCopy.cpp
SPOUTSDK/SpoutGL/SpoutUtils.h
SPOUTSDK/SpoutGL/SpoutUtils.cpp
```

All copied files are byte-for-byte upstream. The only local additions are this
README, the `CMakeLists.txt` wrapper, and the license copy.

`SpoutDX.cpp` implements its own DX11 sender and receiver; it does not depend on
the OpenGL `SpoutSender`/`SpoutReceiver`/`Spout`/`SpoutGL` classes. Those files,
the examples, binaries, Visual Studio projects, PDFs, and the rest of the
196 MB upstream repository are intentionally not vendored. `SpoutLibrary` is
also not needed.

## Building

`CMakeLists.txt` defines a static `spout2` target. Consumers can either link it:

```cmake
add_subdirectory(third_party/spout2)
target_link_libraries(my_target PRIVATE spout2)
```

or compile the `.cpp` files above and add these include directories:

```text
third_party/spout2/SPOUTSDK/SpoutDirectX/SpoutDX
third_party/spout2/SPOUTSDK/SpoutGL
```

The `spout2` target links the Windows system libraries used by this subset:
`d3d11`, `dxgi`, `d3d9`, `shlwapi`, `shell32`, `advapi32`, `version`, `ole32`,
`oleaut32`, and `uuid`.

## Updating

When bumping the pin, copy the same files from the new upstream tag, update the
tag/commit/date above, and re-run the Windows sender build. Do not fetch the
SDK during a build.
