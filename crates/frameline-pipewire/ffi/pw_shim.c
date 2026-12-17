#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <pipewire/pipewire.h>
#include <spa/param/video/format-utils.h>
#include <spa/utils/string.h>

enum { WIDTH = 1920, HEIGHT = 1080, FRAME_BYTES = WIDTH * HEIGHT * 3 / 2 };

static const struct spa_pod *build_format(struct spa_pod_builder *b)
{
    return spa_pod_builder_add_object(b, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat,
        SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
        SPA_FORMAT_VIDEO_format, SPA_POD_Id(SPA_VIDEO_FORMAT_NV12),
        SPA_FORMAT_VIDEO_size, SPA_POD_Rectangle(&SPA_RECTANGLE(WIDTH, HEIGHT)),
        SPA_FORMAT_VIDEO_framerate, SPA_POD_Fraction(&SPA_FRACTION(30, 1)),
        SPA_FORMAT_VIDEO_colorMatrix, SPA_POD_Id(SPA_VIDEO_COLOR_MATRIX_BT709),
        SPA_FORMAT_VIDEO_colorRange, SPA_POD_Id(SPA_VIDEO_COLOR_RANGE_16_235),
        SPA_FORMAT_VIDEO_transferFunction, SPA_POD_Id(SPA_VIDEO_TRANSFER_BT709),
        SPA_FORMAT_VIDEO_colorPrimaries, SPA_POD_Id(SPA_VIDEO_COLOR_PRIMARIES_BT709));
}

static const struct spa_pod *build_buffers(struct spa_pod_builder *b)
{
    return spa_pod_builder_add_object(b, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(4, 2, 16),
        SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
        SPA_PARAM_BUFFERS_size, SPA_POD_Int(FRAME_BYTES),
        SPA_PARAM_BUFFERS_stride, SPA_POD_Int(WIDTH),
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int(1 << SPA_DATA_MemFd));
}

static bool matches_format(const struct spa_pod *pod)
{
    struct spa_video_info info = {0};
    const struct spa_video_info_raw *r = &info.info.raw;
    return spa_format_video_parse(pod, &info) >= 0 &&
        info.media_subtype == SPA_MEDIA_SUBTYPE_raw &&
        r->format == SPA_VIDEO_FORMAT_NV12 && !(r->flags & SPA_VIDEO_FLAG_MODIFIER) &&
        r->size.width == WIDTH && r->size.height == HEIGHT &&
        r->framerate.num == 30 && r->framerate.denom == 1 &&
        r->color_matrix == SPA_VIDEO_COLOR_MATRIX_BT709 &&
        r->color_range == SPA_VIDEO_COLOR_RANGE_16_235 &&
        r->transfer_function == SPA_VIDEO_TRANSFER_BT709 &&
        r->color_primaries == SPA_VIDEO_COLOR_PRIMARIES_BT709;
}

// Round-trip the actual SPA pods without needing a running daemon.
bool frameline_pw_check_format(size_t frame_bytes)
{
    uint64_t storage[128];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(storage, sizeof(storage));
    const struct spa_pod *format = build_format(&b);
    const struct spa_pod *buffers = build_buffers(&b);
    int32_t size, stride, blocks, mask;
    uint32_t count, choice;
    if (!format || !buffers || SPA_POD_OBJECT_ID(format) != SPA_PARAM_EnumFormat ||
        !matches_format(format) || SPA_POD_OBJECT_ID(buffers) != SPA_PARAM_Buffers ||
        spa_pod_parse_object(buffers, SPA_TYPE_OBJECT_ParamBuffers, NULL,
            SPA_PARAM_BUFFERS_size, SPA_POD_Int(&size),
            SPA_PARAM_BUFFERS_stride, SPA_POD_Int(&stride),
            SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(&blocks)) < 0)
        return false;
    const struct spa_pod_prop *p = spa_pod_find_prop(buffers, NULL, SPA_PARAM_BUFFERS_dataType);
    return p && spa_pod_get_int(spa_pod_get_values(&p->value, &count, &choice), &mask) == 0 &&
        choice == SPA_CHOICE_Flags && count == 1 && mask == (1 << SPA_DATA_MemFd) &&
        blocks == 1 && stride == WIDTH && size == FRAME_BYTES && frame_bytes == FRAME_BYTES;
}

struct link_entry {
    struct spa_list list;
    uint32_t id, output;
};

struct frame {
    uint8_t *live;
    const uint8_t *slate;
    int64_t pts;
};

struct camera {
    struct pw_thread_loop *thread;
    struct pw_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_registry *registry;
    struct pw_stream *stream;
    struct spa_hook registry_hook, stream_hook;
    struct spa_source *wake, *timer;
    bool started, streaming;
    struct spa_list links;
    uint32_t node_id;
    _Atomic uint32_t consumers;
    _Atomic int error;

    // Only pending and dirty are shared with producers. The loop owns current.
    pthread_mutex_t lock;
    bool dirty;
    struct frame pending, current;
    uint64_t seq;
};

// Globals can precede the stream's node id. Retain their output nodes so
// changing state never loses a link or turns a stream probe into demand.
static void recount(struct camera *c)
{
    uint32_t count = 0;
    struct link_entry *link;
    spa_list_for_each(link, &c->links, list) {
        if (c->node_id != PW_ID_ANY && link->output == c->node_id)
            count++;
    }
    atomic_store(&c->consumers, count);
}

static void on_global(void *data, uint32_t id, uint32_t permissions, const char *type,
                      uint32_t version, const struct spa_dict *props)
{
    (void)permissions;
    (void)version;
    struct camera *c = data;
    uint32_t output;
    if (strcmp(type, PW_TYPE_INTERFACE_Link) != 0 || !props ||
        !spa_atou32(spa_dict_lookup(props, PW_KEY_LINK_OUTPUT_NODE), &output, 10))
        return;
    struct link_entry *link;
    spa_list_for_each(link, &c->links, list) {
        if (link->id == id) {
            link->output = output;
            recount(c);
            return;
        }
    }
    link = malloc(sizeof(*link));
    if (!link)
        return;
    link->id = id;
    link->output = output;
    spa_list_append(&c->links, &link->list);
    recount(c);
}

static void on_remove(void *data, uint32_t id)
{
    struct camera *c = data;
    struct link_entry *link;
    spa_list_for_each(link, &c->links, list) {
        if (link->id == id) {
            spa_list_remove(&link->list);
            free(link);
            recount(c);
            return;
        }
    }
}

static const struct pw_registry_events registry_events = {
    .version = PW_VERSION_REGISTRY_EVENTS,
    .global = on_global,
    .global_remove = on_remove,
};

static void on_param(void *data, uint32_t id, const struct spa_pod *param)
{
    struct camera *c = data;
    if (id != SPA_PARAM_Format || !param)
        return;
    if (!matches_format(param)) {
        pw_stream_set_error(c->stream, -EINVAL, "Unsupported camera format");
        return;
    }
    uint64_t storage[128];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(storage, sizeof(storage));
    const struct spa_pod *params[] = {
        build_buffers(&b),
        spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
            SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header),
            SPA_PARAM_META_size, SPA_POD_Int((int)sizeof(struct spa_meta_header))),
    };
    int rc = pw_stream_update_params(c->stream, params, SPA_N_ELEMENTS(params));
    if (rc < 0)
        pw_stream_set_error(c->stream, rc, "Cannot configure camera buffers");
}

// A process callback can beat the wake event on resume. Both callbacks run
// on the loop, so the producer can reuse the old live buffer after the swap.
static void consume_pending(struct camera *c)
{
    pthread_mutex_lock(&c->lock);
    if (c->dirty) {
        struct frame tmp = c->current;
        c->current = c->pending;
        c->pending = tmp;
        c->dirty = false;
    }
    pthread_mutex_unlock(&c->lock);
}

static void on_process(void *data)
{
    struct camera *c = data;
    consume_pending(c);
    struct pw_buffer *out = pw_stream_dequeue_buffer(c->stream);
    if (!out)
        return;
    struct spa_buffer *buf = out->buffer;
    struct spa_data *d = buf->datas;
    if (buf->n_datas != 1 || !d || d->type != SPA_DATA_MemFd || !d->data ||
        !d->chunk || d->maxsize < FRAME_BYTES) {
        pw_stream_return_buffer(c->stream, out);
        pw_stream_set_error(c->stream, -EINVAL, "Expected a mapped NV12 MemFd");
        return;
    }

    const struct frame *frame = &c->current;
    memcpy(d->data, frame->slate ? frame->slate : frame->live, FRAME_BYTES);
    *d->chunk = (struct spa_chunk){ .size = FRAME_BYTES, .stride = WIDTH };
    struct spa_meta_header *h = spa_buffer_find_meta_data(buf, SPA_META_Header, sizeof(*h));
    if (h) {
        int64_t pts = frame->pts;
        if (frame->slate) {
            struct timespec ts;
            clock_gettime(CLOCK_MONOTONIC, &ts);
            pts = ts.tv_sec * SPA_NSEC_PER_SEC + ts.tv_nsec;
        }
        *h = (struct spa_meta_header){ .pts = pts, .seq = c->seq++ };
    }
    out->size = 1;
    pw_stream_queue_buffer(c->stream, out);
}

// The event coalesces submissions. Only the loop calls into the stream.
// A one-shot timer keeps a static slate flowing at 5 fps until live resumes.
static void on_wake(void *data, uint64_t count)
{
    (void)count;
    struct camera *c = data;
    consume_pending(c);
    if (!c->streaming)
        return;
    struct timespec delay = { .tv_nsec = 200000000 };
    pw_loop_update_timer(c->loop, c->timer, c->current.slate ? &delay : NULL, NULL, false);
    pw_stream_trigger_process(c->stream);
}

static void on_state(void *data, enum pw_stream_state old,
                     enum pw_stream_state state, const char *error)
{
    (void)error;
    struct camera *c = data;
    c->streaming = state == PW_STREAM_STATE_STREAMING;
    c->node_id = state >= PW_STREAM_STATE_PAUSED ? pw_stream_get_node_id(c->stream) : PW_ID_ANY;
    recount(c);
    atomic_store(&c->error, state <= PW_STREAM_STATE_UNCONNECTED ? -EPIPE : 0);
    pw_thread_loop_signal(c->thread, false);
    if (c->streaming)
        pw_loop_signal_event(c->loop, c->wake);
    else if (old == PW_STREAM_STATE_STREAMING)
        pw_loop_update_timer(c->loop, c->timer, NULL, NULL, false);
}

static const struct pw_stream_events stream_events = {
    .version = PW_VERSION_STREAM_EVENTS,
    .state_changed = on_state,
    .param_changed = on_param,
    .process = on_process,
};

int frameline_pw_error(const struct camera *c)
{
    return atomic_load(&c->error);
}

uint32_t frameline_pw_consumers(const struct camera *c)
{
    return atomic_load(&c->consumers);
}

int frameline_pw_push(struct camera *c, const uint8_t *bytes, int64_t pts, bool slate)
{
    int rc = atomic_load(&c->error);
    if (rc < 0)
        return rc;
    pthread_mutex_lock(&c->lock);
    // Slate storage is immutable and owned by the Rust handle until close.
    c->pending.slate = slate ? bytes : NULL;
    if (!slate)
        memcpy(c->pending.live, bytes, FRAME_BYTES);
    c->pending.pts = pts;
    c->dirty = true;
    pthread_mutex_unlock(&c->lock);
    return pw_loop_signal_event(c->loop, c->wake);
}

void frameline_pw_close(struct camera *c)
{
    if (c->started)
        pw_thread_loop_stop(c->thread);
    if (c->stream) {
        spa_hook_remove(&c->stream_hook);
        pw_stream_destroy(c->stream);
    }
    if (c->registry)
        pw_proxy_destroy((struct pw_proxy *)c->registry);
    if (c->core)
        pw_core_disconnect(c->core);
    if (c->context)
        pw_context_destroy(c->context);
    if (c->timer)
        pw_loop_destroy_source(c->loop, c->timer);
    if (c->wake)
        pw_loop_destroy_source(c->loop, c->wake);
    if (c->thread)
        pw_thread_loop_destroy(c->thread);
    struct link_entry *link;
    spa_list_consume(link, &c->links, list) {
        spa_list_remove(&link->list);
        free(link);
    }
    pthread_mutex_destroy(&c->lock);
    free(c->current.live);
    free(c->pending.live);
    free(c);
}

static int neg_errno(int fallback)
{
    return errno > 0 ? -errno : -fallback;
}

static int start(struct camera *c)
{
    c->thread = pw_thread_loop_new("frameline-camera", NULL);
    if (!c->thread)
        return neg_errno(ENOMEM);
    c->loop = pw_thread_loop_get_loop(c->thread);
    if (!c->loop)
        return neg_errno(EIO);
    c->wake = pw_loop_add_event(c->loop, on_wake, c);
    if (!c->wake)
        return neg_errno(ENOMEM);
    c->timer = pw_loop_add_timer(c->loop, on_wake, c);
    if (!c->timer)
        return neg_errno(ENOMEM);
    c->context = pw_context_new(c->loop, NULL, 0);
    if (!c->context)
        return neg_errno(ENOMEM);
    c->core = pw_context_connect(c->context, NULL, 0);
    if (!c->core)
        return neg_errno(ECONNREFUSED);
    c->registry = pw_core_get_registry(c->core, PW_VERSION_REGISTRY, 0);
    if (!c->registry)
        return neg_errno(EIO);
    int rc = pw_registry_add_listener(c->registry, &c->registry_hook, &registry_events, c);
    if (rc < 0)
        return rc;

    struct pw_properties *props = pw_properties_new(
        PW_KEY_NODE_NAME, "frameline-hero13",
        PW_KEY_NODE_DESCRIPTION, "GoPro HERO13 Black",
        PW_KEY_MEDIA_TYPE, "Video",
        PW_KEY_MEDIA_CATEGORY, "Source",
        PW_KEY_MEDIA_CLASS, "Video/Source",
        PW_KEY_MEDIA_ROLE, "Camera", NULL);
    if (!props)
        return neg_errno(ENOMEM);
    c->stream = pw_stream_new(c->core, "GoPro HERO13 Black", props);
    if (!c->stream)
        return neg_errno(ENOMEM);
    pw_stream_add_listener(c->stream, &c->stream_hook, &stream_events, c);
    uint64_t storage[128];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(storage, sizeof(storage));
    const struct spa_pod *params[] = { build_format(&b), build_buffers(&b) };
    rc = pw_thread_loop_start(c->thread);
    if (rc < 0)
        return rc;
    c->started = true;

    // Connect can synchronously invoke on_state, which signals this loop.
    pw_thread_loop_lock(c->thread);
    rc = pw_stream_connect(c->stream, PW_DIRECTION_OUTPUT, PW_ID_ANY,
        PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_NO_CONVERT,
        params, SPA_N_ELEMENTS(params));

    // Wait for registration, never for a consumer.
    struct timespec deadline;
    if (rc >= 0)
        rc = pw_thread_loop_get_time(c->thread, &deadline, 2 * SPA_NSEC_PER_SEC);
    while (rc >= 0 && c->node_id == PW_ID_ANY && !atomic_load(&c->error))
        rc = pw_thread_loop_timed_wait_full(c->thread, &deadline);
    if (rc >= 0)
        rc = atomic_load(&c->error);
    pw_thread_loop_unlock(c->thread);
    return rc;
}

int frameline_pw_open(struct camera **out, const uint8_t *initial, size_t frame_bytes)
{
    if (frame_bytes != FRAME_BYTES)
        return -EINVAL;
    struct camera *c = calloc(1, sizeof(*c));
    if (!c)
        return -ENOMEM;
    int rc = pthread_mutex_init(&c->lock, NULL);
    if (rc != 0) {
        free(c);
        return -rc;
    }
    spa_list_init(&c->links);
    c->node_id = PW_ID_ANY;
    c->current.slate = initial;
    c->current.live = malloc(FRAME_BYTES);
    c->pending.live = malloc(FRAME_BYTES);
    rc = c->current.live && c->pending.live ? start(c) : -ENOMEM;
    if (rc < 0) {
        frameline_pw_close(c);
        return rc;
    }
    *out = c;
    return 0;
}

struct camera *frameline_pw_test_error_camera(int error)
{
    struct camera *c = calloc(1, sizeof(*c));
    if (!c)
        return NULL;
    if (pthread_mutex_init(&c->lock, NULL) != 0) {
        free(c);
        return NULL;
    }
    spa_list_init(&c->links);
    c->node_id = PW_ID_ANY;
    atomic_store(&c->error, error);
    return c;
}

bool frameline_pw_check_errno(void)
{
    int saved = errno;
    errno = 0;
    bool ok = neg_errno(ENOMEM) == -ENOMEM;
    errno = EACCES;
    ok &= neg_errno(EIO) == -EACCES;
    errno = saved;
    return ok;
}

// Drive callbacks explicitly without a server or a background thread. The
// unconnected stream has no output buffers, so inspect what process selected.
bool frameline_pw_check_handoff(const uint8_t *live, const uint8_t *privacy)
{
    struct camera c = { .lock = PTHREAD_MUTEX_INITIALIZER };
    const struct pw_stream_events events = { .version = PW_VERSION_STREAM_EVENTS };
    bool ok = false;
    c.loop = pw_loop_new(NULL);
    if (!c.loop)
        goto done;
    c.wake = pw_loop_add_event(c.loop, on_wake, &c);
    c.stream = pw_stream_new_simple(c.loop, "handoff", NULL, &events, &c);
    c.current.live = malloc(FRAME_BYTES);
    c.pending.live = malloc(FRAME_BYTES);
    if (!c.wake || !c.stream || !c.current.live || !c.pending.live)
        goto done;

    for (int wake_first = 0; wake_first <= 1; ++wake_first) {
        // Coalesce two live submissions and check the latest copy and PTS.
        c.streaming = true;
        if (frameline_pw_push(&c, privacy, 1, false) < 0 ||
            frameline_pw_push(&c, live, 2, false) < 0)
            goto done;
        on_process(&c);
        if (c.dirty || c.current.slate || c.current.pts != 2 ||
            c.current.live == live || memcmp(c.current.live, live, FRAME_BYTES) != 0)
            goto done;

        c.streaming = false;
        if (frameline_pw_push(&c, privacy, 0, true) < 0)
            goto done;
        if (wake_first) {
            on_wake(&c, 1);
            if (c.dirty || c.current.slate != privacy)
                goto done;
        }
        c.streaming = true;
        on_process(&c);
        if (c.dirty || c.current.slate != privacy)
            goto done;
    }
    ok = true;
done:
    if (c.stream)
        pw_stream_destroy(c.stream);
    if (c.wake)
        pw_loop_destroy_source(c.loop, c.wake);
    if (c.loop)
        pw_loop_destroy(c.loop);
    pthread_mutex_destroy(&c.lock);
    free(c.current.live);
    free(c.pending.live);
    return ok;
}

// Exercise the same listener paths with out-of-order registration and id reuse.
bool frameline_pw_check_links(void)
{
    struct camera c = { .node_id = PW_ID_ANY };
    spa_list_init(&c.links);
    struct spa_dict_item output = SPA_DICT_ITEM_INIT(PW_KEY_LINK_OUTPUT_NODE, "42");
    const struct spa_dict props = SPA_DICT_INIT(&output, 1);
    on_global(&c, 1, 0, PW_TYPE_INTERFACE_Node, 0, &props);
    on_global(&c, 2, 0, PW_TYPE_INTERFACE_Link, 0, &props);
    bool ok = frameline_pw_consumers(&c) == 0;
    c.node_id = 42;
    recount(&c);
    ok &= frameline_pw_consumers(&c) == 1;
    on_global(&c, 2, 0, PW_TYPE_INTERFACE_Link, 0, &props);
    on_global(&c, 3, 0, PW_TYPE_INTERFACE_Link, 0, &props);
    output.value = "43";
    on_global(&c, 4, 0, PW_TYPE_INTERFACE_Link, 0, &props);
    ok &= frameline_pw_consumers(&c) == 2;
    on_remove(&c, 2);
    ok &= frameline_pw_consumers(&c) == 1;
    c.node_id = PW_ID_ANY;
    recount(&c);
    ok &= frameline_pw_consumers(&c) == 0;
    c.node_id = 43;
    recount(&c);
    ok &= frameline_pw_consumers(&c) == 1;
    on_remove(&c, 3);
    on_remove(&c, 4);
    return ok && frameline_pw_consumers(&c) == 0;
}
