// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Host-only unit test for receive_policy.h. It intentionally does not link
// Windows or GStreamer; tests/receive_policy.rs compiles and runs it when a C++
// compiler is available.

#include <cassert>
#include <cstdint>
#include <iostream>

#include "receive_policy.h"

using spout2src::ReceiveState;
using spout2src::ReceiveTick;
using spout2src::update_receive_state;

static ReceiveState
initial_state ()
{
  return ReceiveState {false, -1};
}

static ReceiveTick
tick (bool connected, bool copied, bool counted, std::int64_t frame)
{
  return ReceiveTick {connected, copied, counted, frame};
}

int
main ()
{
  {
    // A fresh uncounted receive advances the heartbeat.
    ReceiveState state = initial_state ();
    assert (update_receive_state (tick (true, true, false, 0), &state));
    assert (!state.frame_count_available);
    assert (state.last_sender_frame == -1);
  }

  {
    // A keyed-mutex timeout (copied == false) must not advance, even though
    // SpoutDX's uncounted IsFrameNew() still reports TRUE.
    ReceiveState state = initial_state ();
    assert (update_receive_state (tick (true, true, false, 0), &state));
    assert (!update_receive_state (tick (true, false, false, 0), &state));
    assert (!state.frame_count_available);
    assert (state.last_sender_frame == -1);

    // The next successful copy recovers the heartbeat.
    assert (update_receive_state (tick (true, true, false, 0), &state));
  }

  {
    // A disconnected sender never advances and clears counter tracking.
    ReceiveState state = ReceiveState {true, 42};
    assert (!update_receive_state (tick (false, false, true, 42), &state));
    assert (!state.frame_count_available);
    assert (state.last_sender_frame == -1);
  }

  {
    // Counted mode advances only when the sender counter advances.
    ReceiveState state = initial_state ();
    assert (update_receive_state (tick (true, true, true, 10), &state));
    assert (state.frame_count_available);
    assert (state.last_sender_frame == 10);

    assert (!update_receive_state (tick (true, true, true, 10), &state));
    assert (state.last_sender_frame == 10);

    assert (update_receive_state (tick (true, true, true, 11), &state));
    assert (state.last_sender_frame == 11);
  }

  {
    // A counted sender that reports zero (frame counting not actually
    // incremented) falls back to copied-tick liveness.
    ReceiveState state = initial_state ();
    assert (update_receive_state (tick (true, true, true, 0), &state));
    assert (!state.frame_count_available);
    assert (state.last_sender_frame == -1);
  }

  {
    // A counted receive with no copy must not advance or leave counter state.
    ReceiveState state = ReceiveState {true, 20};
    assert (!update_receive_state (tick (true, false, true, 21), &state));
    assert (!state.frame_count_available);
    assert (state.last_sender_frame == -1);
  }

  std::cout << "receive_policy: all checks passed\n";
  return 0;
}
