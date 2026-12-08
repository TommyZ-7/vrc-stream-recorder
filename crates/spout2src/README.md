# vrc-spout2src

GStreamer source element `spout2src` (packaged as `gstspout2.dll`). It receives
Spout2 Direct3D 11 shared textures as `video/x-raw(memory:D3D11Memory)` and
repeats the newest frame at a constant frame rate while the sender is idle.

## Receive timing and `last-frame-time`

The element outputs at the negotiated constant frame rate. When the sender
skips a frame, or disappears, the last received texture is copied into a fresh
`GstD3D11Memory` buffer.

`last-frame-time` is a monotonic timestamp in microseconds:

- With Spout frame counting enabled and a sender that increments its counter,
  it advances only when the sender frame count advances.
- Otherwise (the default Spout configuration) Spout cannot distinguish an idle
  sender from a new frame, so the property advances on every successful receive
  tick. It still stops advancing when the sender disappears.
- It stays 0 until the first frame is received.

The controller watchdog should treat a stalled `last-frame-time` as a missing
sender, not as proof that the sender content changed.

## License

The plugin is licensed under **LGPL-2.1-or-later**. The full license text is in
[`LICENSE.LGPL-2.1`](LICENSE.LGPL-2.1). The VRC Stream Recorder application
remains GPL-3.0-or-later.

The release packaging task (W12) must bundle this license file together with
the Spout2 BSD-2 license in `third_party/spout2/LICENSE`.
