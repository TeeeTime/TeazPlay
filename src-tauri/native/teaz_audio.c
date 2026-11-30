/*
 * TeazPlay – thin C bridge to FFmpeg's AAC decoder (AAC-LC / AAC-ELD) and libswresample.
 * Keeping FFmpeg struct access in C avoids depending on FFmpeg's struct layout from Rust.
 *
 * Output is always interleaved 32-bit float stereo at the requested sample rate.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libavutil/mem.h>
#include <libswresample/swresample.h>

typedef struct teaz_audio_decoder {
    AVCodecContext *ctx;
    AVPacket *pkt;
    AVFrame *frame;
    SwrContext *swr;
    int out_rate;
    int swr_in_rate;
    int swr_in_format;
    int swr_in_channels;
} teaz_audio_decoder;

void teaz_audio_close(teaz_audio_decoder *d)
{
    if (!d)
        return;
    swr_free(&d->swr);
    av_frame_free(&d->frame);
    av_packet_free(&d->pkt);
    avcodec_free_context(&d->ctx);
    av_free(d);
}

teaz_audio_decoder *teaz_audio_open(const uint8_t *asc, int asc_len, int sample_rate, int channels, int out_rate)
{
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_AAC);
    if (!codec || asc_len <= 0 || out_rate <= 0)
        return NULL;

    teaz_audio_decoder *d = av_mallocz(sizeof(*d));
    if (!d)
        return NULL;
    d->out_rate = out_rate;
    d->ctx = avcodec_alloc_context3(codec);
    d->pkt = av_packet_alloc();
    d->frame = av_frame_alloc();
    if (!d->ctx || !d->pkt || !d->frame)
        goto fail;

    d->ctx->extradata = av_mallocz(asc_len + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!d->ctx->extradata)
        goto fail;
    memcpy(d->ctx->extradata, asc, asc_len);
    d->ctx->extradata_size = asc_len;
    d->ctx->sample_rate = sample_rate;
    av_channel_layout_default(&d->ctx->ch_layout, channels);

    if (avcodec_open2(d->ctx, codec, NULL) < 0)
        goto fail;
    return d;

fail:
    teaz_audio_close(d);
    return NULL;
}

static int ensure_resampler(teaz_audio_decoder *d, const AVFrame *f)
{
    if (d->swr && d->swr_in_rate == f->sample_rate && d->swr_in_format == f->format &&
        d->swr_in_channels == f->ch_layout.nb_channels)
        return 0;

    swr_free(&d->swr);
    AVChannelLayout out_layout = AV_CHANNEL_LAYOUT_STEREO;
    int ret = swr_alloc_set_opts2(&d->swr, &out_layout, AV_SAMPLE_FMT_FLT, d->out_rate,
                                  &f->ch_layout, (enum AVSampleFormat)f->format, f->sample_rate, 0, NULL);
    if (ret < 0)
        return ret;
    ret = swr_init(d->swr);
    if (ret < 0) {
        swr_free(&d->swr);
        return ret;
    }
    d->swr_in_rate = f->sample_rate;
    d->swr_in_format = f->format;
    d->swr_in_channels = f->ch_layout.nb_channels;
    return 0;
}

/*
 * Decodes one raw AAC access unit. Writes up to `capacity` stereo frames to `out`.
 * Returns the number of stereo frames written, or a negative FFmpeg error code.
 */
int teaz_audio_decode(teaz_audio_decoder *d, const uint8_t *data, int len, float *out, int capacity)
{
    if (!d || !data || len <= 0)
        return AVERROR(EINVAL);

    int ret = av_new_packet(d->pkt, len);
    if (ret < 0)
        return ret;
    memcpy(d->pkt->data, data, len);
    ret = avcodec_send_packet(d->ctx, d->pkt);
    av_packet_unref(d->pkt);
    if (ret < 0)
        return ret;

    int total = 0;
    while ((ret = avcodec_receive_frame(d->ctx, d->frame)) >= 0) {
        int err = ensure_resampler(d, d->frame);
        if (err < 0) {
            av_frame_unref(d->frame);
            return err;
        }
        uint8_t *dst = (uint8_t *)(out + (size_t)total * 2);
        int n = swr_convert(d->swr, &dst, capacity - total,
                            (const uint8_t **)d->frame->extended_data, d->frame->nb_samples);
        av_frame_unref(d->frame);
        if (n < 0)
            return n;
        total += n;
    }
    if (ret != AVERROR(EAGAIN) && ret != AVERROR_EOF)
        return ret;
    return total;
}
