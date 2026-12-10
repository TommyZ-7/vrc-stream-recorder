/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * spout2src: a GStreamer source element that receives frames from a Spout2
 * Direct3D 11 sender.
 */

#ifndef __GST_SPOUT2_SRC_H__
#define __GST_SPOUT2_SRC_H__

#include <gst/gst.h>
#include <gst/base/gstbasesrc.h>
#include <gst/video/video.h>
#include <gst/d3d11/gstd3d11.h>

class spoutDX;

G_BEGIN_DECLS

#define GST_TYPE_SPOUT2_SRC (gst_spout2_src_get_type ())
G_DECLARE_FINAL_TYPE (GstSpout2Src, gst_spout2_src, GST, SPOUT2_SRC, GstBaseSrc)

struct _GstSpout2Src
{
  GstBaseSrc parent;

  /* Name of the Spout2 sender to connect to. */
  gchar *sender_name;

  /* Requested output frame rate in frames per second. */
  guint framerate;

  /* Monotonic time of the last received sender frame, or 0 if none yet.
   * Written and read under GST_OBJECT_LOCK. */
  guint64 last_frame_time;

  /* Adapter LUID selected by the receiver, or 0 while unknown.
   * Written and read under GST_OBJECT_LOCK. */
  gint64 adapter_luid;

  /* Runtime state, valid between start and stop. */
  GstD3D11Device *device;
  spoutDX *receiver;
  /* Private receive target. It is cleared to black on creation and always
   * holds either the latest copied sender frame or the previous valid frame. */
  ID3D11Texture2D *last_texture;
  GstVideoInfo info;
  GstVideoFormat video_format;
  guint width;
  guint height;
  guint fps_n;
  guint fps_d;
  GstClockTime period;
  GstClockID clock_id;
  gboolean flushing;
  guint64 frame_index;

  /* Spout frame counting is only usable when the Spout registry setting is
   * enabled and the sender actually increments its counter. When it is not
   * usable, last-frame-time means "last successful receive tick" rather than
   * "last distinct sender frame". */
  gboolean frame_count_available;
  gint64 last_sender_frame;

  /* A sender resize/format change cannot be negotiated in place: the
   * negotiated caps and pooled textures still have the old size. The element
   * posts one `spout2src-format-change` bus message per distinct new format
   * and keeps repeating the previous valid texture until the controller
   * splits the recording and rebuilds the pipeline. */
  gboolean renegotiation_pending;
  guint pending_width;
  guint pending_height;
  guint pending_dxgi_format;
};

G_END_DECLS

#endif /* __GST_SPOUT2_SRC_H__ */
