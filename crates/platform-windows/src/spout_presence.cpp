/* SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Lightweight Spout2 sender-name presence check.
 *
 * The immediate-mode watcher calls this every 500 ms. It only reads the
 * Spout sender-name shared memory map; it never creates a GStreamer element or
 * a Direct3D device. The full start preflight still runs the `spout2src`
 * PLAYING probe.
 *
 * Return values are tri-state so the Rust watcher can distinguish a failed
 * probe from a healthy absent sender:
 *   1  sender registered
 *   0  sender set read successfully, sender not registered
 *  -1  invalid arguments or an internal failure
 */

#include <windows.h>

#include "SpoutSenderNames.h"

class SenderNamePresence : public spoutSenderNames {
public:
    enum class Result {
        Present,
        Absent,
        Failure,
    };

    Result Check(const char* sender_name)
    {
        // GetSenderSet is protected in spoutSenderNames. A false return means
        // the shared map could not be created, opened, or locked, which must
        // not be reported as an absent sender.
        std::set<std::string> sender_names;
        if (!GetSenderSet(sender_names)) {
            return Result::Failure;
        }

        return sender_names.find(sender_name) != sender_names.end()
            ? Result::Present
            : Result::Absent;
    }
};

extern "C" __declspec(dllexport) int vrc_spout_sender_present(
    const char* sender_name)
{
    if (sender_name == nullptr || sender_name[0] == '\0') {
        return -1;
    }

    // No C++ exception may cross the extern "C" boundary.
    try {
        SenderNamePresence sender_names;
        switch (sender_names.Check(sender_name)) {
        case SenderNamePresence::Result::Present:
            return 1;
        case SenderNamePresence::Result::Absent:
            return 0;
        case SenderNamePresence::Result::Failure:
            return -1;
        }
    } catch (...) {
        return -1;
    }

    return -1;
}
