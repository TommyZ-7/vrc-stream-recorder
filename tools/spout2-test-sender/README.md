# spout2-test-sender

A small Windows D3D11 sender that publishes a moving BGRA test pattern through
the vendored Spout2 `SpoutDX` sender. It is used to smoke-test the Windows
capture path and as the source for the `spout2src` receiver tests.

Target: Windows 11 with Direct3D 11. The sender uses the default DXGI adapter
(pass-through, no adapter selection option yet).

## Build

From the repository root, in a Visual Studio developer shell (or any shell
where `cmake` can find the MSVC toolchain):

```powershell
cmake -S tools/spout2-test-sender -B build-spout2-sender -A x64
cmake --build build-spout2-sender --config Release
```

The CMake project adds `third_party/spout2` as a static library. It does not
download or fetch anything at configure/build time. CMake uses the installed
Visual Studio generator; only `-A x64` fixes the target architecture. The
Spout2 SDK is pinned in
[`third_party/spout2/README.md`](../../third_party/spout2/README.md) (BSD-2,
tag `2.007h`).

## Usage

```text
spout2-test-sender.exe [options]

  --sender <name>   Spout sender name (default: VRCSender1)
  --width <px>      Frame width (default: 1920)
  --height <px>     Frame height (default: 1080)
  --fps <n>         Frames per second (default: 60)
  --seconds <n>     Run time in seconds; 0 = forever (default: 0)
  --check           Create the device/sender, send one frame, exit
  --help            Show help
```

`--check` creates the D3D11 device and prints/validates the adapter LUID, then
probes a legacy shared texture with the same flags SpoutDX uses. Only when that
probe yields a non-null share handle does it open the Spout sender and send one
frame. It exits 0 only when the LUID is available, the probe and sender
initialization succeed, and the sender exposes a non-null share handle. It does
not loop.

Examples:

```powershell
# Validate device, DXGI adapter, LUID, and Spout shared-texture creation.
.\build-spout2-sender\Release\spout2-test-sender.exe --check

# Send 1080p60 until Ctrl+C.
.\build-spout2-sender\Release\spout2-test-sender.exe --sender VRCSender1

# Send a 2-second 1280x720 test pattern.
.\build-spout2-sender\Release\spout2-test-sender.exe --sender VRCSender1 `
  --width 1280 --height 720 --fps 60 --seconds 2
```

The tool prints the D3D11 driver type (hardware or WARP), feature level, DXGI
adapter name, vendor/device IDs, and the adapter LUID, for example:

```text
[spout2-test-sender] D3D11 device: hardware, feature level 11_0
[spout2-test-sender] adapter: AMD Radeon RX 7900 XTX
[spout2-test-sender] adapter LUID: 0x000000000000A1B2 (high=0x00000000 low=0x0000A1B2)
```

If a Spout sender with the requested name already exists, SpoutDX registers an
incremented name (for example `VRCSender1_1`); the tool prints the actual name.

Ctrl+C (or `--seconds`) performs an orderly shutdown. Exit code is 0 on a clean
run, 1 on a device/sender/frame failure, and 2 on invalid arguments.

## Test pattern

Each frame is a 32-bit BGRA texture with a horizontal/vertical colour gradient,
a moving white vertical bar, and a thinner orange bar. It is a dynamic D3D11
texture updated through `Map(D3D11_MAP_WRITE_DISCARD)` and sent with
`SpoutDX::SendTexture`.

## WARP caveat

The tool falls back to the WARP software adapter when no D3D11 hardware device
is available. WARP may not support the shared textures Spout requires, so
`--check`/sending can fail there even though device creation succeeds. Before
creating the sender, the tool probes the same legacy D3D11 shared-texture flags
SpoutDX uses and requires a non-null `IDXGIResource::GetSharedHandle`; this makes
WARP fail cleanly instead of reaching an unchecked SpoutDX failure path. This
is why the Windows CI runtime check is `continue-on-error`; shared-texture and
send behaviour must be accepted manually on the real AMD Windows 11 machine.
