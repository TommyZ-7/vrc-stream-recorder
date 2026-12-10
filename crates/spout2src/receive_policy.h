/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * Pure receive/heartbeat policy for spout2src.
 *
 * This header deliberately has no Windows, Direct3D, or GStreamer
 * dependencies so the policy can be compiled and tested on any host. The
 * element feeds one ReceiveTick per create() call after SpoutDX has attempted
 * the receive; only ticks that actually copied a sender texture are allowed to
 * advance `last-frame-time`.
 */

#ifndef __SPOUT2SRC_RECEIVE_POLICY_H__
#define __SPOUT2SRC_RECEIVE_POLICY_H__

#include <cstdint>

namespace spout2src
{

/* Persisted per-element receive state. `last-frame-time` is a separate
 * monotonic timestamp maintained by the element; keeping the state here makes
 * the heartbeat rule independent of GLib and testable. */
struct ReceiveState
{
  /* TRUE once a usable Spout sender frame counter has been observed. */
  bool frame_count_available;
  /* Last sender frame counter accepted by the heartbeat. */
  std::int64_t last_sender_frame;
};

/* One receive attempt. */
struct ReceiveTick
{
  /* SpoutDX still has a connected sender. */
  bool connected;
  /* SpoutDX actually acquired the shared texture and ran CopyResource.
   * IsFrameNew() is not proof: in uncounted mode it is a constant TRUE, and a
   * keyed-mutex timeout leaves it stale. */
  bool copied;
  /* Spout frame counting is enabled and the count is usable. */
  bool counted;
  /* Sender frame counter reported by SpoutDX. */
  std::int64_t sender_frame;
};

/* Update `state` and report whether last-frame-time should advance.
 *
 * Rules:
 *   - A disconnected or not-copied tick never advances the heartbeat and
 *     resets the counter tracking. A frozen sender that keeps a keyed mutex
 *     locked therefore stops looking alive after the first timeout.
 *   - With a usable counter, the heartbeat advances only when the counter
 *     advances. A repeated counter is not a new frame even if SpoutDX copied
 *     the same texture again.
 *   - Without a usable counter (the default Spout configuration), a copied
 *     tick is the best available liveness evidence.
 */
inline bool update_receive_state (const ReceiveTick & tick, ReceiveState * state)
{
  if (!tick.connected || !tick.copied) {
    state->frame_count_available = false;
    state->last_sender_frame = -1;
    return false;
  }

  if (tick.counted && tick.sender_frame > 0) {
    if (state->frame_count_available &&
        tick.sender_frame == state->last_sender_frame) {
      return false;
    }

    state->frame_count_available = true;
    state->last_sender_frame = tick.sender_frame;
    return true;
  }

  state->frame_count_available = false;
  state->last_sender_frame = -1;
  return true;
}

} /* namespace spout2src */

#endif /* __SPOUT2SRC_RECEIVE_POLICY_H__ */
