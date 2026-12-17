#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext_vaapi.h>
#include <libavutil/imgutils.h>
#include <va/va_drm.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    AVCodecContext *codec;
    AVFrame *frame, *download;
    AVPacket *packet;
    VADisplay display;
    int hw_failed;
    uint8_t *pixels;
    unsigned capacity;
} Decoder;

static enum AVPixelFormat select_va(AVCodecContext *ctx, const enum AVPixelFormat *formats)
{
    for (; *formats != AV_PIX_FMT_NONE; ++formats)
        if (*formats == AV_PIX_FMT_VAAPI)
            return *formats;
    // FFmpeg retries get_format without VAAPI if hardware setup failed.
    Decoder *d = ctx->opaque;
    d->hw_failed = 1;
    return AV_PIX_FMT_NONE; // Reopen a software-only context on failure.
}

static void close_codec(Decoder *d)
{
    av_frame_unref(d->frame);
    av_frame_unref(d->download);
    avcodec_free_context(&d->codec);
    if (d->display)
        vaTerminate(d->display);
    d->display = NULL;
}

void gp_decoder_free(Decoder *d)
{
    if (!d)
        return;
    if (d->codec)
        close_codec(d);
    av_frame_free(&d->frame);
    av_frame_free(&d->download);
    av_packet_free(&d->packet);
    av_free(d->pixels);
    free(d);
}

static int open_codec(Decoder *d, int fd)
{
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_H264);
    AVCodecContext *ctx = d->codec = avcodec_alloc_context3(codec);
    if (!ctx || !codec)
        return -1;
    ctx->thread_count = 1;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->max_pixels = 4096 * 4096;
    if (fd >= 0) {
        ctx->hw_device_ctx = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_VAAPI);
        if (!ctx->hw_device_ctx)
            return -1;
        AVHWDeviceContext *device = (AVHWDeviceContext *)ctx->hw_device_ctx->data;
        AVVAAPIDeviceContext *va = device->hwctx;
        d->display = vaGetDisplayDRM(fd);
        int major, minor;
        if (!d->display || vaInitialize(d->display, &major, &minor) != VA_STATUS_SUCCESS)
            return -1;
        va->display = d->display;
        if (av_hwdevice_ctx_init(ctx->hw_device_ctx) < 0)
            return -1;
        ctx->opaque = d;
        ctx->get_format = select_va;
        ctx->extra_hw_frames = 2;
    }
    return avcodec_open2(ctx, codec, NULL);
}

// The caller keeps fd open until gp_decoder_free.
Decoder *gp_decoder_new(int fd)
{
    Decoder *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    d->packet = av_packet_alloc();
    d->frame = av_frame_alloc();
    d->download = av_frame_alloc();
    if (d->packet && d->frame && d->download) {
        if (fd >= 0) {
            if (open_codec(d, fd) >= 0)
                return d;
            close_codec(d);
        }
        if (open_codec(d, -1) >= 0)
            return d;
    }
    gp_decoder_free(d);
    return NULL;
}

static int decode_one(Decoder *d, const uint8_t *input, int len)
{
    av_packet_unref(d->packet);
    int ret = av_new_packet(d->packet, len);
    if (ret < 0)
        return ret;
    memcpy(d->packet->data, input, len); // av_new_packet provides zero padding.

    av_frame_unref(d->frame);
    av_frame_unref(d->download);
    // Output left over from a previous AU must not inherit this AU's metadata.
    // Retry the unconsumed packet only while receive makes forward progress.
    while ((ret = avcodec_send_packet(d->codec, d->packet)) == AVERROR(EAGAIN)) {
        ret = avcodec_receive_frame(d->codec, d->frame);
        if (ret < 0)
            return ret;
        av_frame_unref(d->frame);
    }
    if (ret < 0)
        return ret;
    ret = avcodec_receive_frame(d->codec, d->frame);
    if (ret == AVERROR(EAGAIN))
        return 0;
    if (ret < 0)
        return ret;
    AVFrame *src = d->frame;
    if (src->format == AV_PIX_FMT_VAAPI) {
        d->download->format = AV_PIX_FMT_NV12;
        ret = av_hwframe_transfer_data(d->download, src, 0);
        if (ret < 0) {
            d->hw_failed = 1;
            return ret;
        }
        src = d->download;
    }

    // Copy the 8-bit samples verbatim. Range conversion belongs to the grader.
    int w = src->width, h = src->height;
    if (w <= 0 || h <= 0 || (w | h) & 1 || (int64_t)w * h > 4096 * 4096)
        return -1;
    if (src->format != AV_PIX_FMT_NV12 && src->format != AV_PIX_FMT_YUV420P &&
        src->format != AV_PIX_FMT_YUVJ420P)
        return -1;
    av_fast_malloc(&d->pixels, &d->capacity, (size_t)w * h * 3 / 2);
    if (!d->pixels)
        return -1;
    av_image_copy_plane(d->pixels, w, src->data[0], src->linesize[0], w, h);
    uint8_t *uv = d->pixels + w * h;
    if (src->format == AV_PIX_FMT_NV12) {
        av_image_copy_plane(uv, w, src->data[1], src->linesize[1], w, h / 2);
    } else {
        for (int y = 0; y < h / 2; ++y) {
            const uint8_t *u = src->data[1] + (ptrdiff_t)y * src->linesize[1];
            const uint8_t *v = src->data[2] + (ptrdiff_t)y * src->linesize[2];
            for (int x = 0; x < w / 2; ++x) {
                *uv++ = u[x];
                *uv++ = v[x];
            }
        }
    }
    return 1;
}

const uint8_t *gp_decode(Decoder *d, const uint8_t *input, int len,
                         int *width, int *height, int *full, int *matrix, int *hardware)
{
    if (!d->codec)
        return NULL;
    int result = decode_one(d, input, len);
    // A missing PPS before the first IDR or a damaged packet can cause
    // AVERROR_INVALIDDATA on a healthy device. Only retry explicit VA failures.
    if (d->display && d->hw_failed) {
        close_codec(d);
        d->hw_failed = 0;
        if (open_codec(d, -1) < 0) {
            close_codec(d);
            return NULL;
        }
        result = decode_one(d, input, len);
    }
    if (result != 1)
        return NULL;
    AVFrame *f = d->frame;
    *hardware = f->format == AV_PIX_FMT_VAAPI;
    *width = *hardware ? d->download->width : f->width;
    *height = *hardware ? d->download->height : f->height;
    *full = f->color_range == AVCOL_RANGE_JPEG || f->format == AV_PIX_FMT_YUVJ420P;
    *matrix = f->colorspace;
    return d->pixels;
}
