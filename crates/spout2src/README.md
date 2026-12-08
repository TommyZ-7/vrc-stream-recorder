# vrc-spout2src

GStreamer source element `spout2src` (packaged as `gstspout2.dll`). It receives
Spout2 Direct3D 11 shared textures as `video/x-raw(memory:D3D11Memory)` and
repeats the newest frame at a constant frame rate while the sender is idle.

## License

The plugin is licensed under **LGPL-2.1-or-later**. The full license text is in
[`LICENSE.LGPL-2.1`](LICENSE.LGPL-2.1). The VRC Stream Recorder application
remains GPL-3.0-or-later.

The release packaging task (W12) must bundle this license file together with
the Spout2 BSD-2 license in `third_party/spout2/LICENSE`.
