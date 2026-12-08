/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * spout2src: a GStreamer source element that receives frames from a Spout2
 * Direct3D 11 sender.
 *
 * Task W3 implements only the element skeleton: factory registration,
 * properties, pad template/caps, and the base-source lifecycle. The actual
 * Spout2 receive and D3D11 copy path is implemented in task W4.
 */

#include "spout2src.h"

GST_DEBUG_CATEGORY_STATIC (gst_spout2_src_debug);
#define GST_CAT_DEFAULT gst_spout2_src_debug

#define DEFAULT_SENDER_NAME "VRCSender1"
#define DEFAULT_FRAMERATE 60

enum
{
  PROP_0,
  PROP_SENDER_NAME,
  PROP_FRAMERATE,
  PROP_LAST_FRAME_TIME,
  PROP_ADAPTER_LUID,
};

static GstStaticPadTemplate gst_spout2_src_template =
    GST_STATIC_PAD_TEMPLATE ("src",
    GST_PAD_SRC,
    GST_PAD_ALWAYS,
    GST_STATIC_CAPS ("video/x-raw(memory:D3D11Memory), "
        "format = (string) { BGRA, RGBA, BGRx }, "
        "width = (int) [ 720, 3840 ], "
        "height = (int) [ 720, 2160 ], "
        "framerate = (fraction) [ 30/1, 60/1 ]"));

G_DEFINE_TYPE (GstSpout2Src, gst_spout2_src, GST_TYPE_BASE_SRC);

static void gst_spout2_src_set_property (GObject * object, guint prop_id,
    const GValue * value, GParamSpec * pspec);
static void gst_spout2_src_get_property (GObject * object, guint prop_id,
    GValue * value, GParamSpec * pspec);
static void gst_spout2_src_finalize (GObject * object);

static GstCaps *gst_spout2_src_get_caps (GstBaseSrc * basesrc,
    GstCaps * filter);
static gboolean gst_spout2_src_start (GstBaseSrc * basesrc);
static gboolean gst_spout2_src_stop (GstBaseSrc * basesrc);
static GstFlowReturn gst_spout2_src_create (GstBaseSrc * basesrc,
    guint64 offset, guint size, GstBuffer ** buf);

static void
gst_spout2_src_class_init (GstSpout2SrcClass * klass)
{
  GObjectClass *gobject_class = G_OBJECT_CLASS (klass);
  GstElementClass *element_class = GST_ELEMENT_CLASS (klass);
  GstBaseSrcClass *basesrc_class = GST_BASE_SRC_CLASS (klass);

  GST_DEBUG_CATEGORY_INIT (gst_spout2_src_debug, "spout2src", 0,
      "Spout2 Direct3D 11 source");

  gobject_class->set_property = gst_spout2_src_set_property;
  gobject_class->get_property = gst_spout2_src_get_property;
  gobject_class->finalize = gst_spout2_src_finalize;

  g_object_class_install_property (gobject_class, PROP_SENDER_NAME,
      g_param_spec_string ("sender-name", "Sender name",
          "Name of the Spout2 sender to receive frames from",
          DEFAULT_SENDER_NAME,
          (GParamFlags) (G_PARAM_READWRITE | G_PARAM_STATIC_STRINGS)));

  g_object_class_install_property (gobject_class, PROP_FRAMERATE,
      g_param_spec_uint ("framerate", "Frame rate",
          "Requested output frame rate in frames per second",
          1, 240, DEFAULT_FRAMERATE,
          (GParamFlags) (G_PARAM_READWRITE | G_PARAM_STATIC_STRINGS)));

  g_object_class_install_property (gobject_class, PROP_LAST_FRAME_TIME,
      g_param_spec_uint64 ("last-frame-time", "Last frame time",
          "Monotonic time of the last received sender frame, or 0 if none",
          0, G_MAXUINT64, 0,
          (GParamFlags) (G_PARAM_READABLE | G_PARAM_STATIC_STRINGS)));

  g_object_class_install_property (gobject_class, PROP_ADAPTER_LUID,
      g_param_spec_int64 ("adapter-luid", "Adapter LUID",
          "LUID of the Direct3D 11 adapter used by the receiver, or 0 if unknown",
          G_MININT64, G_MAXINT64, 0,
          (GParamFlags) (G_PARAM_READABLE | G_PARAM_STATIC_STRINGS)));

  gst_element_class_set_static_metadata (element_class,
      "Spout2 Direct3D 11 source", "Source/Video",
      "Receives video frames from a Spout2 Direct3D 11 sender",
      "VRC Stream Recorder contributors");

  gst_element_class_add_static_pad_template (element_class,
      &gst_spout2_src_template);

  basesrc_class->get_caps = gst_spout2_src_get_caps;
  basesrc_class->start = gst_spout2_src_start;
  basesrc_class->stop = gst_spout2_src_stop;
  basesrc_class->create = gst_spout2_src_create;
}

static void
gst_spout2_src_init (GstSpout2Src * src)
{
  src->sender_name = g_strdup (DEFAULT_SENDER_NAME);
  src->framerate = DEFAULT_FRAMERATE;
  src->last_frame_time = 0;
  src->adapter_luid = 0;

  gst_base_src_set_live (GST_BASE_SRC (src), TRUE);
  gst_base_src_set_format (GST_BASE_SRC (src), GST_FORMAT_TIME);
}

static void
gst_spout2_src_set_property (GObject * object, guint prop_id,
    const GValue * value, GParamSpec * pspec)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (object);

  switch (prop_id) {
    case PROP_SENDER_NAME:{
      const gchar *name = g_value_get_string (value);

      g_free (src->sender_name);
      src->sender_name =
          g_strdup ((name != NULL && *name != '\0') ? name :
          DEFAULT_SENDER_NAME);
      break;
    }
    case PROP_FRAMERATE:
      src->framerate = g_value_get_uint (value);
      break;
    default:
      G_OBJECT_WARN_INVALID_PROPERTY_ID (object, prop_id, pspec);
      break;
  }
}

static void
gst_spout2_src_get_property (GObject * object, guint prop_id,
    GValue * value, GParamSpec * pspec)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (object);

  switch (prop_id) {
    case PROP_SENDER_NAME:
      g_value_set_string (value, src->sender_name);
      break;
    case PROP_FRAMERATE:
      g_value_set_uint (value, src->framerate);
      break;
    case PROP_LAST_FRAME_TIME:
      g_value_set_uint64 (value, src->last_frame_time);
      break;
    case PROP_ADAPTER_LUID:
      g_value_set_int64 (value, src->adapter_luid);
      break;
    default:
      G_OBJECT_WARN_INVALID_PROPERTY_ID (object, prop_id, pspec);
      break;
  }
}

static void
gst_spout2_src_finalize (GObject * object)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (object);

  g_free (src->sender_name);
  src->sender_name = NULL;

  G_OBJECT_CLASS (gst_spout2_src_parent_class)->finalize (object);
}

static GstCaps *
gst_spout2_src_get_caps (GstBaseSrc * basesrc, GstCaps * filter)
{
  GstCaps *caps;

  caps = gst_pad_get_pad_template_caps (GST_BASE_SRC_PAD (basesrc));

  if (filter != NULL) {
    GstCaps *filtered;

    filtered = gst_caps_intersect_full (filter, caps,
        GST_CAPS_INTERSECT_FIRST);
    gst_caps_unref (caps);
    caps = filtered;
  }

  return caps;
}

static gboolean
gst_spout2_src_start (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  src->last_frame_time = 0;
  src->adapter_luid = 0;

  gst_base_src_set_live (basesrc, TRUE);

  GST_INFO_OBJECT (src,
      "spout2src skeleton started for sender '%s' at %u fps; "
      "the D3D11 receive path is implemented in task W4",
      src->sender_name, src->framerate);

  return TRUE;
}

static gboolean
gst_spout2_src_stop (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  GST_INFO_OBJECT (src, "spout2src stopped");

  return TRUE;
}

static GstFlowReturn
gst_spout2_src_create (GstBaseSrc * basesrc, guint64 offset, guint size,
    GstBuffer ** buf)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  (void) offset;
  (void) size;
  (void) buf;

  GST_ELEMENT_ERROR (src, LIBRARY, INIT,
      ("spout2src is not implemented yet"),
      ("The Spout2 receive path is added in task W4; this build only "
          "registers the element."));

  return GST_FLOW_ERROR;
}
