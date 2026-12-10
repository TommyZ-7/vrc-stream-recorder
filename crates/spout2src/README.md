# vrc-spout2src

GStreamer source element `spout2src` (packaged as `gstspout2.dll`). It receives
Spout2 Direct3D 11 shared textures as `video/x-raw(memory:D3D11Memory)` and
repeats the newest frame at a constant frame rate while the sender is idle.

## Receive timing and `last-frame-time`

The element outputs at the negotiated constant frame rate. When the sender
skips a frame, or disappears, the last received texture is copied into a fresh
`GstD3D11Memory` buffer.

`last-frame-time` is a monotonic timestamp in microseconds:

- It advances only when SpoutDX actually acquired the shared texture and
  copied it into the element's receive texture. `IsFrameNew()` is not used as
  proof: with Spout frame counting disabled it is always true, and a keyed
  mutex timeout leaves it stale, so a hung sender can no longer keep the
  heartbeat alive.
- With Spout frame counting enabled and a sender that increments its counter,
  it advances only when the sender frame count advances.
- Otherwise (the default Spout configuration) it advances on every successful
  receive tick. It still stops advancing when the sender disappears or its
  keyed mutex cannot be acquired.
- It stays 0 until the first frame is received.

A sender resize or format change while streaming is not a fatal pipeline
error. The element posts a `spout2src-format-change` element message with
`width`, `height`, and `dxgi-format` fields and keeps repeating the previous
valid texture until the controller splits the recording and rebuilds the
pipeline at the new size.

BGRx senders (`DXGI_FORMAT_B8G8R8X8_UNORM`, format 88) are rejected with a
clear unsupported-format error. GStreamer has no D3D11 BGRx format mapping, and
a raw `CopyResource` cannot convert DXGI 88 into the BGRA texture
`GstD3D11Memory` uses. VRChat's documented Spout camera output is BGRA (DXGI
87), so this affects only non-standard senders or future format changes; a
shader/SRV conversion path is required to support them.

The controller watchdog should treat a stalled `last-frame-time` as a missing
sender, not as proof that the sender content changed.

## License

The plugin is licensed under **LGPL-2.1-or-later**. The full license text is in
[`LICENSE.LGPL-2.1`](LICENSE.LGPL-2.1). The VRC Stream Recorder application
remains GPL-3.0-or-later.

The release packaging task (W12) must bundle this license file together with
the Spout2 BSD-2 license in `third_party/spout2/LICENSE`.
