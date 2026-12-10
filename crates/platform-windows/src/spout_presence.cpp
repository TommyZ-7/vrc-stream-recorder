/* SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Lightweight Spout2 sender-name presence check.
 *
 * The immediate-mode watcher calls this every 500 ms. It only reads the
 * Spout sender-name shared memory map; it never creates a GStreamer element or
 * a Direct3D device. The full start preflight still runs the `spout2src`
 * PLAYING probe.
 */

#include <windows.h>

#include "SpoutSenderNames.h"

extern "C" __declspec(dllexport) int vrc_spout_sender_present(
    const char* sender_name)
{
    if (sender_name == nullptr || sender_name[0] == '\0') {
        return 0;
    }

    spoutSenderNames sender_names;
    return sender_names.FindSenderName(sender_name) ? 1 : 0;
}
