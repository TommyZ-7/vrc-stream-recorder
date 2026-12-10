/* SPDX-License-Identifier: LGPL-2.1-or-later
 *
 * spout2src: a GStreamer source element that receives frames from a Spout2
 * Direct3D 11 sender.
 *
 * Task W4 implements the receive path:
 *
 *   - start() finds the sender, creates a GstD3D11Device on the sender's
 *     adapter, and makes SpoutDX use that exact D3D11 device.
 *   - create() ticks at the requested frame rate and receives the newest
 *     sender texture into an owned D3D11 texture. Every output buffer is a
 *     fresh GstD3D11Memory texture copied from that receive texture, so an
 *     idle sender, a disappeared sender, or a skipped keyed-mutex copy repeats
 *     a defined previous frame instead of uninitialised pool memory.
 *   - last-frame-time advances only when SpoutDX actually acquired and copied
 *     the sender texture. With the default uncounted Spout configuration it
 *     advances on each successful receive tick; with frame counting it still
 *     requires the sender counter to advance. A keyed-mutex timeout or a
 *     disconnected sender never advances it, so the controller watchdog works.
 *
 * A sender resize or format change cannot be renegotiated in place. The element
 * posts a `spout2src-format-change` element message and keeps repeating the
 * previous valid texture until the controller splits the recording. It does not
 * post a fatal STREAM/FORMAT error.
 *
 * SpoutDX::ReceiveTexture(ID3D11Texture2D **) performs the sender texture
 * keyed-mutex AcquireSync/ReleaseSync around CopyResource internally. This
 * element must not acquire the same keyed mutex again.
 */

#include <windows.h>

#include <d3d11.h>
#include <dxgi.h>

#include <cstring>

#include "spout2src.h"
#include "receive_policy.h"

#include <gst/video/gstvideometa.h>

#include "SpoutDX.h"

GST_DEBUG_CATEGORY_STATIC (gst_spout2_src_debug);
#define GST_CAT_DEFAULT gst_spout2_src_debug

#define DEFAULT_SENDER_NAME "VRCSender1"
#define DEFAULT_FRAMERATE 60

/* Non-fatal element message posted when the sender size or format changes
 * while streaming. The controller maps it to a resolution split; it must not
 * be treated as a fatal pipeline error. */
#define SPOUT_FORMAT_CHANGE_MESSAGE "spout2src-format-change"

#define MIN_FRAME_WIDTH 720
#define MIN_FRAME_HEIGHT 720
#define MAX_FRAME_WIDTH 3840
#define MAX_FRAME_HEIGHT 2160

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
        "format = (string) { BGRA, RGBA }, "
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
static gboolean gst_spout2_src_set_caps (GstBaseSrc * basesrc,
    GstCaps * caps);
static gboolean gst_spout2_src_decide_allocation (GstBaseSrc * basesrc,
    GstQuery * query);
static gboolean gst_spout2_src_start (GstBaseSrc * basesrc);
static gboolean gst_spout2_src_stop (GstBaseSrc * basesrc);
static gboolean gst_spout2_src_unlock (GstBaseSrc * basesrc);
static gboolean gst_spout2_src_unlock_stop (GstBaseSrc * basesrc);
static gboolean gst_spout2_src_query (GstBaseSrc * basesrc, GstQuery * query);
static GstFlowReturn gst_spout2_src_create (GstBaseSrc * basesrc,
    guint64 offset, guint size, GstBuffer ** buf);

static void gst_spout2_src_set_context (GstElement * element,
    GstContext * context);

static GstVideoFormat
gst_spout2_src_video_format_from_dxgi (DWORD dxgi_format)
{
  switch (dxgi_format) {
    case DXGI_FORMAT_B8G8R8A8_UNORM:
      return GST_VIDEO_FORMAT_BGRA;
    case DXGI_FORMAT_R8G8B8A8_UNORM:
      return GST_VIDEO_FORMAT_RGBA;
      /* DXGI_FORMAT_B8G8R8X8_UNORM is deliberately unsupported: GStreamer's
       * BGRx maps to DXGI_FORMAT_B8G8R8A8_UNORM, so a real BGRx sender (88)
       * cannot be copied into a GstD3D11Memory BGRx texture. VRChat's
       * documented Spout camera output is BGRA (87); supporting a future BGRx
       * sender needs a shader/SRV conversion rather than CopyResource. */
    case DXGI_FORMAT_B8G8R8X8_UNORM:
      return GST_VIDEO_FORMAT_UNKNOWN;
      /* SpoutDX maps the legacy D3D9 formats 21/22 to
       * DXGI_FORMAT_B8G8R8A8_UNORM when it opens the shared texture, so both
       * must be advertised as BGRA or CopyResource fails on a format mismatch. */
    case 21:
    case 22:
      return GST_VIDEO_FORMAT_BGRA;
    default:
      return GST_VIDEO_FORMAT_UNKNOWN;
  }
}

static void
gst_spout2_src_clear_runtime (GstSpout2Src * src)
{
  GST_OBJECT_LOCK (src);
  if (src->clock_id) {
    gst_clock_id_unschedule (src->clock_id);
    gst_clock_id_unref (src->clock_id);
    src->clock_id = NULL;
  }
  GST_OBJECT_UNLOCK (src);

  if (src->last_texture) {
    src->last_texture->Release ();
    src->last_texture = NULL;
  }

  if (src->receiver) {
    /* ReleaseReceiver handles the keyed-mutex/shared-texture cleanup. */
    src->receiver->ReleaseReceiver ();
    src->receiver->CloseDirectX11 ();
    delete src->receiver;
    src->receiver = NULL;
  }

  gst_clear_object (&src->device);

  src->width = 0;
  src->height = 0;
  src->video_format = GST_VIDEO_FORMAT_UNKNOWN;
  src->frame_index = 0;
  src->frame_count_available = FALSE;
  src->last_sender_frame = -1;
  src->renegotiation_pending = FALSE;
  src->pending_width = 0;
  src->pending_height = 0;
  src->pending_dxgi_format = 0;
  gst_video_info_init (&src->info);
}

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
          30, 60, DEFAULT_FRAMERATE,
          (GParamFlags) (G_PARAM_READWRITE | G_PARAM_STATIC_STRINGS)));

  g_object_class_install_property (gobject_class, PROP_LAST_FRAME_TIME,
      g_param_spec_uint64 ("last-frame-time", "Last frame time",
          "Monotonic time of the last received sender frame. When the sender "
          "does not provide Spout frame counting, this is the last successful "
          "receive tick instead; 0 means no frame yet",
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

  element_class->set_context = gst_spout2_src_set_context;

  gst_element_class_add_static_pad_template (element_class,
      &gst_spout2_src_template);

  basesrc_class->get_caps = gst_spout2_src_get_caps;
  basesrc_class->set_caps = gst_spout2_src_set_caps;
  basesrc_class->decide_allocation = gst_spout2_src_decide_allocation;
  basesrc_class->start = gst_spout2_src_start;
  basesrc_class->stop = gst_spout2_src_stop;
  basesrc_class->unlock = gst_spout2_src_unlock;
  basesrc_class->unlock_stop = gst_spout2_src_unlock_stop;
  basesrc_class->query = gst_spout2_src_query;
  basesrc_class->create = gst_spout2_src_create;
}

static void
gst_spout2_src_init (GstSpout2Src * src)
{
  src->sender_name = g_strdup (DEFAULT_SENDER_NAME);
  src->framerate = DEFAULT_FRAMERATE;
  src->last_frame_time = 0;
  src->adapter_luid = 0;
  src->device = NULL;
  src->receiver = NULL;
  src->last_texture = NULL;
  src->video_format = GST_VIDEO_FORMAT_UNKNOWN;
  src->width = 0;
  src->height = 0;
  src->fps_n = DEFAULT_FRAMERATE;
  src->fps_d = 1;
  src->period = gst_util_uint64_scale (GST_SECOND, 1, DEFAULT_FRAMERATE);
  src->clock_id = NULL;
  src->flushing = FALSE;
  src->frame_index = 0;
  src->frame_count_available = FALSE;
  src->last_sender_frame = -1;
  src->renegotiation_pending = FALSE;
  src->pending_width = 0;
  src->pending_height = 0;
  src->pending_dxgi_format = 0;
  gst_video_info_init (&src->info);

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
      GST_OBJECT_LOCK (src);
      g_value_set_uint64 (value, src->last_frame_time);
      GST_OBJECT_UNLOCK (src);
      break;
    case PROP_ADAPTER_LUID:
      GST_OBJECT_LOCK (src);
      g_value_set_int64 (value, src->adapter_luid);
      GST_OBJECT_UNLOCK (src);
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

  gst_spout2_src_clear_runtime (src);

  g_free (src->sender_name);
  src->sender_name = NULL;

  G_OBJECT_CLASS (gst_spout2_src_parent_class)->finalize (object);
}

static GstCaps *
gst_spout2_src_get_caps (GstBaseSrc * basesrc, GstCaps * filter)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);
  GstCaps *caps;

  if (src->width > 0 && src->height > 0 &&
      src->video_format != GST_VIDEO_FORMAT_UNKNOWN) {
    GstCapsFeatures *features;

    caps = gst_caps_new_simple ("video/x-raw",
        "format", G_TYPE_STRING,
        gst_video_format_to_string (src->video_format),
        "width", G_TYPE_INT, (gint) src->width,
        "height", G_TYPE_INT, (gint) src->height,
        "framerate", GST_TYPE_FRACTION, (gint) src->framerate, 1, NULL);
    features =
        gst_caps_features_new (GST_CAPS_FEATURE_MEMORY_D3D11_MEMORY, NULL);
    gst_caps_set_features (caps, 0, features);
  } else {
    caps = gst_pad_get_pad_template_caps (GST_BASE_SRC_PAD (basesrc));
  }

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
gst_spout2_src_set_caps (GstBaseSrc * basesrc, GstCaps * caps)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);
  GstVideoInfo info;
  gint fps_n;
  gint fps_d;

  if (!gst_video_info_from_caps (&info, caps)) {
    GST_ERROR_OBJECT (src, "Failed to parse negotiated caps");
    return FALSE;
  }

  if (GST_VIDEO_INFO_FORMAT (&info) != src->video_format ||
      (guint) GST_VIDEO_INFO_WIDTH (&info) != src->width ||
      (guint) GST_VIDEO_INFO_HEIGHT (&info) != src->height) {
    GST_ERROR_OBJECT (src,
        "Negotiated caps %" GST_PTR_FORMAT
        " do not match the sender (%ux%u, %s)", caps, src->width, src->height,
        gst_video_format_to_string (src->video_format));
    return FALSE;
  }

  fps_n = GST_VIDEO_INFO_FPS_N (&info);
  fps_d = GST_VIDEO_INFO_FPS_D (&info);
  if (fps_n <= 0 || fps_d <= 0) {
    GST_ERROR_OBJECT (src, "Invalid negotiated frame rate %d/%d", fps_n, fps_d);
    return FALSE;
  }

  src->info = info;
  src->fps_n = (guint) fps_n;
  src->fps_d = (guint) fps_d;

  GST_OBJECT_LOCK (src);
  {
    GstClockTime period =
        gst_util_uint64_scale (GST_SECOND, src->fps_d, src->fps_n);

    if (period != src->period) {
      /* A periodic clock ID keeps its original interval. Drop it so the next
       * create() rebuilds the tick schedule with the negotiated period. */
      if (src->clock_id != NULL) {
        gst_clock_id_unschedule (src->clock_id);
        gst_clock_id_unref (src->clock_id);
        src->clock_id = NULL;
      }
      src->period = period;
    }
  }
  GST_OBJECT_UNLOCK (src);

  gst_base_src_set_blocksize (basesrc, GST_VIDEO_INFO_SIZE (&info));

  return TRUE;
}

static gboolean
gst_spout2_src_decide_allocation (GstBaseSrc * basesrc, GstQuery * query)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);
  GstCaps *caps = NULL;
  GstBufferPool *pool = NULL;
  GstStructure *config;
  GstVideoInfo vinfo;
  GstD3D11AllocationParams *params;
  GstD3D11Format device_format;
  GstCapsFeatures *features;
  guint size;
  guint min;
  guint max;
  guint bind_flags = D3D11_BIND_SHADER_RESOURCE;
  gboolean update_pool;

  gst_query_parse_allocation (query, &caps, NULL);
  if (caps == NULL) {
    GST_ERROR_OBJECT (src, "Allocation query has no caps");
    return FALSE;
  }

  if (!gst_video_info_from_caps (&vinfo, caps)) {
    GST_ERROR_OBJECT (src, "Failed to parse allocation caps %" GST_PTR_FORMAT,
        caps);
    return FALSE;
  }

  features = gst_caps_get_features (caps, 0);
  if (features == NULL || !gst_caps_features_contains (features,
          GST_CAPS_FEATURE_MEMORY_D3D11_MEMORY)) {
    GST_ERROR_OBJECT (src, "Allocation caps are not D3D11Memory caps");
    return FALSE;
  }

  if (src->device == NULL) {
    GST_ERROR_OBJECT (src, "No D3D11 device for allocation");
    return FALSE;
  }

  if (gst_query_get_n_allocation_pools (query) > 0) {
    gst_query_parse_nth_allocation_pool (query, 0, &pool, &size, &min, &max);
    update_pool = TRUE;
  } else {
    size = (guint) GST_VIDEO_INFO_SIZE (&vinfo);
    min = 0;
    max = 0;
    update_pool = FALSE;
  }

  if (pool != NULL) {
    if (!GST_IS_D3D11_BUFFER_POOL (pool) ||
        GST_D3D11_BUFFER_POOL (pool)->device != src->device) {
      gst_clear_object (&pool);
    }
  }

  if (pool == NULL)
    pool = gst_d3d11_buffer_pool_new (src->device);

  if (pool == NULL) {
    GST_ERROR_OBJECT (src, "Failed to create D3D11 buffer pool");
    return FALSE;
  }

  /* Keep at least two buffers: this is a live source and downstream may hold
   * one while the next frame is produced. */
  if (min < 2)
    min = 2;
  if (max != 0 && max < min)
    max = min;

  config = gst_buffer_pool_get_config (pool);
  gst_buffer_pool_config_set_params (config, caps, size, min, max);
  gst_buffer_pool_config_add_option (config,
      GST_BUFFER_POOL_OPTION_VIDEO_META);

  if (gst_d3d11_device_get_format (src->device,
          GST_VIDEO_INFO_FORMAT (&vinfo), &device_format)) {
    if ((device_format.format_support[0] & D3D11_FORMAT_SUPPORT_RENDER_TARGET)
        != 0) {
      bind_flags |= D3D11_BIND_RENDER_TARGET;
    } else if ((device_format.format_support[0] &
            D3D11_FORMAT_SUPPORT_TYPED_UNORDERED_ACCESS_VIEW) != 0) {
      bind_flags |= D3D11_BIND_UNORDERED_ACCESS;
    }
  }

  params = gst_buffer_pool_config_get_d3d11_allocation_params (config);
  if (params == NULL) {
    params = gst_d3d11_allocation_params_new (src->device, &vinfo,
        GST_D3D11_ALLOCATION_FLAG_DEFAULT, bind_flags, 0);
  } else {
    gst_d3d11_allocation_params_set_bind_flags (params, bind_flags);
  }

  if (params == NULL) {
    GST_ERROR_OBJECT (src, "Failed to create D3D11 allocation params");
    gst_object_unref (pool);
    return FALSE;
  }

  gst_buffer_pool_config_set_d3d11_allocation_params (config, params);
  gst_d3d11_allocation_params_free (params);

  if (!gst_buffer_pool_set_config (pool, config)) {
    GST_ERROR_OBJECT (src, "Failed to configure D3D11 buffer pool");
    gst_object_unref (pool);
    return FALSE;
  }

  if (update_pool)
    gst_query_set_nth_allocation_pool (query, 0, pool, size, min, max);
  else
    gst_query_add_allocation_pool (query, pool, size, min, max);

  gst_object_unref (pool);
  return TRUE;
}

/* Resolve the DXGI adapter that owns the sender's shared texture.
 *
 * GetSenderAdapter() probes every adapter by opening the sender share handle on
 * a throw-away device. A negative result therefore means the sender is not
 * reachable from this process (typically a removed device or an inaccessible
 * share handle), not merely that its adapter is unknown. Falling back to
 * adapter 0 would accept a sender that can never be copied. */
static gboolean
gst_spout2_src_sender_adapter_luid (GstSpout2Src * src, gint64 * luid_out)
{
  int adapter_index;
  IDXGIAdapter *adapter;
  DXGI_ADAPTER_DESC desc;
  gint64 luid = 0;

  adapter_index = src->receiver->GetSenderAdapter (src->sender_name, NULL, 0);
  if (adapter_index < 0)
    return FALSE;

  adapter = src->receiver->GetAdapterPointer (adapter_index);
  if (adapter == NULL)
    return FALSE;

  if (SUCCEEDED (adapter->GetDesc (&desc)))
    luid = gst_d3d11_luid_to_int64 (&desc.AdapterLuid);

  adapter->Release ();

  if (luid == 0)
    return FALSE;

  *luid_out = luid;
  return TRUE;
}

static gboolean
gst_spout2_src_start (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);
  guint width = 0;
  guint height = 0;
  DWORD dw_format = 0;
  HANDLE share_handle = NULL;
  GstVideoFormat video_format;
  GstD3D11Format device_format;
  gint64 adapter_luid;
  gint64 device_luid = 0;

  gst_spout2_src_clear_runtime (src);

  GST_OBJECT_LOCK (src);
  src->last_frame_time = 0;
  src->adapter_luid = 0;
  GST_OBJECT_UNLOCK (src);
  src->flushing = FALSE;
  src->frame_index = 0;
  src->frame_count_available = FALSE;
  src->last_sender_frame = -1;
  src->renegotiation_pending = FALSE;
  src->pending_width = 0;
  src->pending_height = 0;
  src->pending_dxgi_format = 0;
  src->fps_n = CLAMP (src->framerate, 30, 60);
  src->fps_d = 1;
  src->period = gst_util_uint64_scale (GST_SECOND, src->fps_d, src->fps_n);

  if (src->sender_name == NULL || src->sender_name[0] == '\0' ||
      strlen (src->sender_name) >= 256) {
    GST_ELEMENT_ERROR (src, RESOURCE, OPEN_READ,
        ("Invalid Spout sender name"),
        ("The sender name must be 1..255 bytes; SpoutDX copies it into a "
            "256-byte buffer."));
    goto error;
  }

  src->receiver = new spoutDX ();
  src->receiver->SetReceiverName (src->sender_name);

  if (!src->receiver->GetSenderInfo (src->sender_name, width, height,
          share_handle, dw_format)) {
    GST_ELEMENT_ERROR (src, RESOURCE, OPEN_READ,
        ("Spout sender '%s' was not found", src->sender_name),
        ("Start VRChat with a Spout2 output named '%s', or run "
            "spout2-test-sender.", src->sender_name));
    goto error;
  }

  video_format = gst_spout2_src_video_format_from_dxgi (dw_format);
  if (video_format == GST_VIDEO_FORMAT_UNKNOWN) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("Spout sender '%s' uses unsupported Direct3D format %u",
            src->sender_name, (guint) dw_format),
        ("Only 8-bit BGRA and RGBA sender textures are supported; BGRx "
            "(DXGI format 88) cannot be copied into GStreamer's BGRx texture."));
    goto error;
  }

  if (share_handle == NULL) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("Spout sender '%s' has no shared texture handle", src->sender_name),
        ("Spout 2.006 memory-share senders are not supported; use a "
            "Direct3D 11 texture sender."));
    goto error;
  }

  if (width < MIN_FRAME_WIDTH || width > MAX_FRAME_WIDTH ||
      height < MIN_FRAME_HEIGHT || height > MAX_FRAME_HEIGHT) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("Spout sender '%s' has unsupported size %ux%u", src->sender_name,
            width, height),
        ("Supported width is %d..%d and height is %d..%d.", MIN_FRAME_WIDTH,
            MAX_FRAME_WIDTH, MIN_FRAME_HEIGHT, MAX_FRAME_HEIGHT));
    goto error;
  }

  src->width = width;
  src->height = height;
  src->video_format = video_format;

  if (!gst_spout2_src_sender_adapter_luid (src, &adapter_luid)) {
    GST_ELEMENT_ERROR (src, RESOURCE, OPEN_READ,
        ("Could not determine the sender adapter for Spout sender '%s'",
            src->sender_name),
        ("The sender's shared texture could not be opened on any graphics "
            "adapter. Make sure the sender and this application run on the "
            "same GPU, or restart the sender."));
    goto error;
  }
  GST_OBJECT_LOCK (src);
  src->adapter_luid = adapter_luid;
  GST_OBJECT_UNLOCK (src);

  if (!gst_d3d11_ensure_element_data_for_adapter_luid (GST_ELEMENT (src),
          adapter_luid, &src->device) || src->device == NULL) {
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("Failed to create a Direct3D 11 device on the sender adapter"),
        ("The Spout sender is visible but its graphics adapter could not be "
            "used by GStreamer."));
    goto error;
  }

  g_object_get (src->device, "adapter-luid", &device_luid, NULL);
  if (device_luid != 0 && device_luid != adapter_luid) {
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("The Direct3D 11 device is not on the Spout sender adapter"),
        ("Sender adapter LUID 0x%" G_GINT64_MODIFIER "x, device LUID 0x%"
            G_GINT64_MODIFIER "x. Restart the sender or select the same GPU "
            "for both applications.", (guint64) adapter_luid,
            (guint64) device_luid));
    goto error;
  }
  if (device_luid != 0) {
    GST_OBJECT_LOCK (src);
    src->adapter_luid = device_luid;
    GST_OBJECT_UNLOCK (src);
  }

  if (!gst_d3d11_device_get_format (src->device, video_format,
          &device_format)) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("The Direct3D 11 device does not support %s textures",
            gst_video_format_to_string (video_format)), (NULL));
    goto error;
  }

  /* Make SpoutDX use GStreamer's device so that the sender texture and the
   * GstD3D11Memory destination texture live on the same adapter and the
   * internal CopyResource in ReceiveTexture() is valid. OpenDirectX11()
   * with an external device does not take ownership of it. */
  if (!src->receiver->OpenDirectX11
      (gst_d3d11_device_get_device_handle (src->device))) {
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("Failed to initialise the Spout2 Direct3D 11 receiver"), (NULL));
    goto error;
  }

  gst_base_src_set_live (basesrc, TRUE);

  GST_INFO_OBJECT (src,
      "receiving Spout sender '%s' (%ux%u, %s) on adapter LUID 0x%"
      G_GINT64_MODIFIER "x at %u fps",
      src->sender_name, src->width, src->height,
      gst_video_format_to_string (src->video_format),
      (guint64) src->adapter_luid, src->framerate);

  return TRUE;

error:
  if (src->receiver) {
    src->receiver->ReleaseReceiver ();
    src->receiver->CloseDirectX11 ();
    delete src->receiver;
    src->receiver = NULL;
  }
  gst_clear_object (&src->device);
  GST_OBJECT_LOCK (src);
  src->adapter_luid = 0;
  src->last_frame_time = 0;
  GST_OBJECT_UNLOCK (src);
  src->width = 0;
  src->height = 0;
  src->video_format = GST_VIDEO_FORMAT_UNKNOWN;
  src->frame_count_available = FALSE;
  src->last_sender_frame = -1;
  src->renegotiation_pending = FALSE;
  src->pending_width = 0;
  src->pending_height = 0;
  src->pending_dxgi_format = 0;
  return FALSE;
}

static gboolean
gst_spout2_src_stop (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  gst_spout2_src_clear_runtime (src);

  GST_OBJECT_LOCK (src);
  src->last_frame_time = 0;
  src->adapter_luid = 0;
  GST_OBJECT_UNLOCK (src);
  src->flushing = FALSE;

  GST_INFO_OBJECT (src, "spout2src stopped");

  return TRUE;
}

static gboolean
gst_spout2_src_unlock (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  GST_OBJECT_LOCK (src);
  src->flushing = TRUE;
  if (src->clock_id)
    gst_clock_id_unschedule (src->clock_id);
  GST_OBJECT_UNLOCK (src);

  return TRUE;
}

static gboolean
gst_spout2_src_unlock_stop (GstBaseSrc * basesrc)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  GST_OBJECT_LOCK (src);
  src->flushing = FALSE;
  GST_OBJECT_UNLOCK (src);

  return TRUE;
}

static void
gst_spout2_src_set_context (GstElement * element, GstContext * context)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (element);
  gint64 adapter_luid;

  GST_OBJECT_LOCK (src);
  adapter_luid = src->adapter_luid;
  GST_OBJECT_UNLOCK (src);

  /* Before start() the sender adapter is unknown, so an arbitrary downstream
   * device must not be accepted: it might be on a different adapter. */
  if (adapter_luid != 0) {
    gst_d3d11_handle_set_context_for_adapter_luid (element, context,
        adapter_luid, &src->device);
  }

  GST_ELEMENT_CLASS (gst_spout2_src_parent_class)->set_context (element,
      context);
}

static gboolean
gst_spout2_src_query (GstBaseSrc * basesrc, GstQuery * query)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);

  switch (GST_QUERY_TYPE (query)) {
    case GST_QUERY_CONTEXT:
      if (gst_d3d11_handle_context_query (GST_ELEMENT (src), query,
              src->device)) {
        return TRUE;
      }
      break;
    case GST_QUERY_LATENCY:{
      GstClockTime period = src->period;

      if (period == 0)
        period = gst_util_uint64_scale (GST_SECOND, 1, DEFAULT_FRAMERATE);
      gst_query_set_latency (query, TRUE, period, GST_CLOCK_TIME_NONE);
      return TRUE;
    }
    default:
      break;
  }

  return GST_BASE_SRC_CLASS (gst_spout2_src_parent_class)->query (basesrc,
      query);
}

static gboolean
gst_spout2_src_wait_for_tick (GstSpout2Src * src)
{
  GstClock *clock;
  GstClockID id = NULL;
  GstClockTime now;
  GstClockReturn ret;

  clock = gst_element_get_clock (GST_ELEMENT (src));
  if (clock == NULL) {
    if (src->frame_index > 0 && src->period > 0)
      g_usleep ((gulong) MAX (src->period / 1000, 1));
    return TRUE;
  }

  GST_OBJECT_LOCK (src);
  if (src->flushing) {
    GST_OBJECT_UNLOCK (src);
    gst_object_unref (clock);
    return FALSE;
  }

  if (src->clock_id == NULL) {
    now = gst_clock_get_time (clock);
    src->clock_id = gst_clock_new_periodic_id (clock, now, src->period);
  }
  if (src->clock_id != NULL)
    id = gst_clock_id_ref (src->clock_id);
  GST_OBJECT_UNLOCK (src);
  gst_object_unref (clock);

  if (id == NULL) {
    if (src->frame_index > 0 && src->period > 0)
      g_usleep ((gulong) MAX (src->period / 1000, 1));
    return TRUE;
  }

  ret = gst_clock_id_wait (id, NULL);
  while (ret == GST_CLOCK_EARLY) {
    /* A clock adjustment can wake a periodic ID before its tick. Wait for the
     * real tick instead of producing a catch-up burst. */
    ret = gst_clock_id_wait (id, NULL);
  }
  gst_clock_id_unref (id);

  return ret == GST_CLOCK_OK;
}

/* Read the sender's current size/format and report a non-fatal change.
 *
 * The negotiated caps, buffer pool, and private receive texture still have the
 * old size, so the element cannot switch formats in place. Post one element
 * message for each distinct new format and let the controller split the
 * recording; continue repeating the previous valid texture meanwhile. */
static gboolean
gst_spout2_src_sender_format_matches (GstSpout2Src * src, guint * width_out,
    guint * height_out, guint * dxgi_format_out)
{
  GstVideoFormat format;
  guint width;
  guint height;
  DWORD dxgi_format;

  width = src->receiver->GetSenderWidth ();
  height = src->receiver->GetSenderHeight ();
  dxgi_format = (DWORD) src->receiver->GetSenderFormat ();
  format = gst_spout2_src_video_format_from_dxgi (dxgi_format);

  if (width_out != NULL)
    *width_out = width;
  if (height_out != NULL)
    *height_out = height;
  if (dxgi_format_out != NULL)
    *dxgi_format_out = (guint) dxgi_format;

  if (width != src->width || height != src->height ||
      format != src->video_format) {
    GST_WARNING_OBJECT (src,
        "Sender changed from %ux%u %s to %ux%u %s (DXGI %u)", src->width,
        src->height, gst_video_format_to_string (src->video_format), width,
        height, gst_video_format_to_string (format), (guint) dxgi_format);
    return FALSE;
  }

  src->renegotiation_pending = FALSE;
  return TRUE;
}

/* Post one `spout2src-format-change` message per distinct sender format. */
static void
gst_spout2_src_post_format_change (GstSpout2Src * src, guint width,
    guint height, guint dxgi_format)
{
  GstStructure *structure;

  if (src->renegotiation_pending &&
      src->pending_width == width && src->pending_height == height &&
      src->pending_dxgi_format == dxgi_format) {
    return;
  }

  src->renegotiation_pending = TRUE;
  src->pending_width = width;
  src->pending_height = height;
  src->pending_dxgi_format = dxgi_format;

  GST_INFO_OBJECT (src,
      "Posting non-fatal sender format change %ux%u (DXGI %u); waiting for a "
      "resolution split", width, height, dxgi_format);

  structure = gst_structure_new (SPOUT_FORMAT_CHANGE_MESSAGE,
      "width", G_TYPE_UINT, width,
      "height", G_TYPE_UINT, height,
      "dxgi-format", G_TYPE_UINT, dxgi_format, NULL);
  gst_element_post_message (GST_ELEMENT (src),
      gst_message_new_element (GST_OBJECT (src), structure));
}

static gboolean
gst_spout2_src_ensure_last_texture (GstSpout2Src * src)
{
  GstD3D11Format device_format;
  D3D11_TEXTURE2D_DESC desc;
  D3D11_RENDER_TARGET_VIEW_DESC rtv_desc;
  ID3D11Texture2D *texture = NULL;
  ID3D11RenderTargetView *rtv = NULL;
  ID3D11Device *device;
  ID3D11DeviceContext *context;
  const FLOAT black[4] = { 0.0f, 0.0f, 0.0f, 1.0f };
  HRESULT hr;

  if (src->last_texture != NULL)
    return TRUE;

  if (!gst_d3d11_device_get_format (src->device, src->video_format,
          &device_format) ||
      device_format.dxgi_format == DXGI_FORMAT_UNKNOWN ||
      (device_format.format_support[0] &
          D3D11_FORMAT_SUPPORT_RENDER_TARGET) == 0) {
    GST_ERROR_OBJECT (src, "No render-target D3D11 format for %s",
        gst_video_format_to_string (src->video_format));
    return FALSE;
  }

  memset (&desc, 0, sizeof (desc));
  desc.Width = src->width;
  desc.Height = src->height;
  desc.MipLevels = 1;
  desc.ArraySize = 1;
  desc.Format = device_format.dxgi_format;
  desc.SampleDesc.Count = 1;
  desc.Usage = D3D11_USAGE_DEFAULT;
  desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;

  device = gst_d3d11_device_get_device_handle (src->device);
  hr = device->CreateTexture2D (&desc, NULL, &texture);
  if (FAILED (hr) || texture == NULL) {
    GST_ERROR_OBJECT (src, "Failed to create the receive texture: 0x%x",
        (guint) hr);
    return FALSE;
  }

  memset (&rtv_desc, 0, sizeof (rtv_desc));
  rtv_desc.Format = desc.Format;
  rtv_desc.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2D;
  rtv_desc.Texture2D.MipSlice = 0;
  hr = device->CreateRenderTargetView (texture, &rtv_desc, &rtv);
  if (FAILED (hr) || rtv == NULL) {
    GST_ERROR_OBJECT (src, "Failed to create the receive RTV: 0x%x",
        (guint) hr);
    texture->Release ();
    return FALSE;
  }

  context = gst_d3d11_device_get_device_context_handle (src->device);
  context->ClearRenderTargetView (rtv, black);
  rtv->Release ();

  src->last_texture = texture;
  return TRUE;
}

static GstFlowReturn
gst_spout2_src_create (GstBaseSrc * basesrc, guint64 offset, guint size,
    GstBuffer ** buf)
{
  GstSpout2Src *src = GST_SPOUT2_SRC (basesrc);
  GstBufferPool *pool;
  GstBuffer *buffer = NULL;
  GstMemory *mem;
  ID3D11Texture2D *dst = NULL;
  ID3D11DeviceContext *context;
  GstFlowReturn ret;
  gboolean connected;
  gboolean new_frame;
  gboolean copied;
  GstClockTime pts;
  GstClockTime next_pts;

  (void) offset;
  (void) size;

  if (buf != NULL)
    *buf = NULL;

  if (src->receiver == NULL || src->device == NULL) {
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("spout2src is not started"), (NULL));
    return GST_FLOW_ERROR;
  }

  if (!gst_spout2_src_wait_for_tick (src))
    return GST_FLOW_FLUSHING;

  pool = gst_base_src_get_buffer_pool (basesrc);
  if (pool == NULL) {
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("No buffer pool was negotiated"), (NULL));
    return GST_FLOW_ERROR;
  }

  buffer = NULL;
  ret = gst_buffer_pool_acquire_buffer (pool, &buffer, NULL);
  gst_object_unref (pool);
  if (ret != GST_FLOW_OK)
    return ret;

  mem = gst_buffer_peek_memory (buffer, 0);
  if (mem == NULL || !gst_is_d3d11_memory (mem)) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("The negotiated buffer is not a GstD3D11Memory buffer"), (NULL));
    gst_buffer_unref (buffer);
    return GST_FLOW_ERROR;
  }

  dst = (ID3D11Texture2D *)
      gst_d3d11_memory_get_resource_handle (GST_D3D11_MEMORY_CAST (mem));
  if (dst == NULL) {
    GST_ELEMENT_ERROR (src, STREAM, FORMAT,
        ("GstD3D11Memory has no texture handle"), (NULL));
    gst_buffer_unref (buffer);
    return GST_FLOW_ERROR;
  }

  /* ID3D11DeviceContext is not thread-safe. GStreamer D3D11 elements share
   * the device lock; hold it while SpoutDX copies into our texture. */
  gst_d3d11_device_lock (src->device);

  if (!gst_spout2_src_ensure_last_texture (src)) {
    gst_d3d11_device_unlock (src->device);
    GST_ELEMENT_ERROR (src, LIBRARY, INIT,
        ("Failed to create the Spout2 receive texture"), (NULL));
    gst_buffer_unref (buffer);
    return GST_FLOW_ERROR;
  }

  new_frame = FALSE;
  copied = FALSE;
  connected = src->receiver->ReceiveTexture (&src->last_texture);
  if (connected) {
    if (src->receiver->IsUpdated ()) {
      guint change_width = 0;
      guint change_height = 0;
      guint change_format = 0;

      /* The sender connected or its shared texture changed. Consume the
       * update flag and retry once so ReceiveTexture can copy a frame. */
      src->frame_count_available = FALSE;
      src->last_sender_frame = -1;
      if (!gst_spout2_src_sender_format_matches (src, &change_width,
              &change_height, &change_format)) {
        /* Keep the old, safely initialised receive texture and let the
         * controller split the recording. This is deliberately not a
         * GStreamer error: a resize must not stop the generic pipeline. */
        gst_spout2_src_post_format_change (src, change_width, change_height,
            change_format);
        connected = FALSE;
      } else {
        connected = src->receiver->ReceiveTexture (&src->last_texture);
        if (connected)
          copied = src->receiver->IsFrameCopied ();
      }
    } else {
      copied = src->receiver->IsFrameCopied ();
    }
  }

  if (connected) {
    gboolean counted = src->receiver->IsFrameCountEnabled ();
    gint64 sender_frame = (gint64) src->receiver->GetSenderFrame ();
    spout2src::ReceiveTick tick;
    spout2src::ReceiveState state;

    tick.connected = connected != FALSE;
    tick.copied = copied != FALSE;
    tick.counted = counted != FALSE;
    tick.sender_frame = sender_frame;
    state.frame_count_available = src->frame_count_available != FALSE;
    state.last_sender_frame = src->last_sender_frame;

    /* The private receive texture is cleared to black and only ever
     * overwritten by a successful SpoutDX copy, so a skipped copy makes the
     * output repeat the previous valid texture rather than uninitialised pool
     * memory. IsFrameNew() is not proof of a copy in uncounted mode; the
     * policy uses SpoutDX's copy flag. */
    new_frame = spout2src::update_receive_state (tick, &state);

    src->frame_count_available = state.frame_count_available ? TRUE : FALSE;
    src->last_sender_frame = state.last_sender_frame;
  } else {
    src->frame_count_available = FALSE;
    src->last_sender_frame = -1;
  }

  if (new_frame) {
    GST_OBJECT_LOCK (src);
    src->last_frame_time = (guint64) g_get_monotonic_time ();
    GST_OBJECT_UNLOCK (src);
  }

  /* Always copy the private receive texture. On a skipped keyed-mutex copy it
   * contains the previous valid frame (or the initial black clear). */
  context = gst_d3d11_device_get_device_context_handle (src->device);
  context->CopyResource (dst, src->last_texture);

  gst_d3d11_device_unlock (src->device);

  if (!gst_buffer_get_video_meta (buffer)) {
    gst_buffer_add_video_meta (buffer, GST_VIDEO_FRAME_FLAG_NONE,
        src->video_format, src->width, src->height);
  }

  pts = gst_util_uint64_scale (src->frame_index,
      GST_SECOND * src->fps_d, src->fps_n);
  next_pts = gst_util_uint64_scale (src->frame_index + 1,
      GST_SECOND * src->fps_d, src->fps_n);

  GST_BUFFER_PTS (buffer) = pts;
  GST_BUFFER_DURATION (buffer) = next_pts - pts;
  GST_BUFFER_OFFSET (buffer) = src->frame_index;
  GST_BUFFER_OFFSET_END (buffer) = src->frame_index + 1;
  src->frame_index++;

  *buf = buffer;
  return GST_FLOW_OK;
}
