/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * spout2src: a GStreamer source element that receives frames from a Spout2
 * Direct3D 11 sender.
 */

#ifndef __GST_SPOUT2_SRC_H__
#define __GST_SPOUT2_SRC_H__

#include <gst/gst.h>
#include <gst/base/gstbasesrc.h>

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

  /* Monotonic time of the last received sender frame, or 0 if none yet. */
  guint64 last_frame_time;

  /* Adapter LUID selected by the receiver, or 0 while unknown. */
  gint64 adapter_luid;
};

G_END_DECLS

#endif /* __GST_SPOUT2_SRC_H__ */
