/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * GStreamer plugin entry point for spout2src.
 *
 * The full LGPL-2.1 license text is in LICENSE.LGPL-2.1 in this directory.
 * Release packaging (W12) must bundle that file with the plugin.
 *
 * The plugin file name must stay `gstspout2.dll`: the GStreamer loader derives
 * the entry-point symbol from the base name and looks for
 * `gst_plugin_spout2_get_desc` here.
 */

#include <gst/gst.h>

#include "spout2src.h"

#ifndef SPOUT2SRC_VERSION
#define SPOUT2SRC_VERSION "0.0.0"
#endif

#define PACKAGE "vrc-stream-recorder"
#define ORIGIN "https://github.com/TommyZ-7/vrc-stream-recorder"

static gboolean
plugin_init (GstPlugin * plugin)
{
  return gst_element_register (plugin, "spout2src", GST_RANK_NONE,
      GST_TYPE_SPOUT2_SRC);
}

GST_PLUGIN_DEFINE (GST_VERSION_MAJOR,
    GST_VERSION_MINOR,
    spout2,
    "Spout2 Direct3D 11 video source",
    plugin_init,
    SPOUT2SRC_VERSION,
    "LGPL", "vrc-spout2src", ORIGIN)
