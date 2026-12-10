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

All copied headers and sources are upstream except for the local patches listed
below. The only local additions are this README, the `CMakeLists.txt` wrapper,
and the license copy.

`SpoutDX.cpp` implements its own DX11 sender and receiver; it does not depend on
the OpenGL `SpoutSender`/`SpoutReceiver`/`Spout`/`SpoutGL` classes. Those files,
the examples, binaries, Visual Studio projects, PDFs, and the rest of the
196 MB upstream repository are intentionally not vendored. `SpoutLibrary` is
also not needed.

## Local patches

Three resource-lifetime and receive-state patches are applied to the pinned
upstream source. They do not change the sender/receiver protocol.

1. `SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.cpp`
   (`spoutDX::GetSenderAdapter`):
   - Releases the temporary `pSharedTexture` opened while probing each adapter.
   - Releases the temporary `pContext` returned by `GetImmediateContext`.
   - Releases the context cached by `spoutdx.CreateDX11device()` for each
     throw-away probe device via `spoutdx.CloseDirectX11()`.
   This fixes a per-start leak of an 8 MB+ shared texture and a D3D11 device
   context when recording starts repeatedly.

2. `SPOUTSDK/SpoutGL/SpoutDirectX.cpp`:
   - `CreateDX11device()` receives the new context in a local variable and only
     stores it when no class device is live. A temporary probe device therefore
     never clobbers a live class device's context, and a leftover temporary
     context is released before it is replaced.
   - `CloseDirectX11()` releases a cached context even when no class device is
     retained, which is the state left after a temporary probe device.

3. `SPOUTSDK/SpoutDirectX/SpoutDX/SpoutDX.h` and `SpoutDX.cpp`:
   - Add `IsFrameCopied()`, backed by `m_bFrameCopied`.
   - `ReceiveTexture()` (both overloads) and `ReceiveImage()` reset the flag on
     entry and set it only when the shared texture was actually copied.
     `IsFrameNew()` is not usable as a liveness signal with frame counting
     disabled (it is always true) or after a keyed-mutex timeout. The
     `spout2src` element uses this flag so a hung sender cannot keep its
     `last-frame-time` heartbeat alive.

When bumping the pin, re-apply these patches and update this section.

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
tag/commit/date above, re-apply the local patches described above, and re-run
the Windows sender build. Do not fetch the SDK during a build.
