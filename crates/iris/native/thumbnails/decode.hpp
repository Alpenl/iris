// The two native hosts provide a seekable stream and load their own signed media runtime.
// No file name enters FFmpeg. The only permitted input is the caller's stream.
#pragma once
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>

extern "C" {
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/display.h>
#include <libswscale/swscale.h>
}

namespace iris {
struct Media {
#ifdef _WIN32
    Library util{"avutil", LIBAVUTIL_VERSION_MAJOR};
    Library codec{"avcodec", LIBAVCODEC_VERSION_MAJOR};
    Library format{"avformat", LIBAVFORMAT_VERSION_MAJOR};
    Library scale{"swscale", LIBSWSCALE_VERSION_MAJOR};
#define BIND(lib, name) decltype(&::name) name = lib.resolve<decltype(&::name)>(#name)
#else
// Quick Look grants native app extensions access to linked frameworks at launch.
#define BIND(lib, name) decltype(&::name) name = &::name
#endif
    BIND(util, av_display_rotation_get);
    BIND(util, av_malloc);
    BIND(util, av_free);
    BIND(util, av_strdup);
    BIND(util, av_frame_alloc);
    BIND(util, av_frame_free);
    BIND(util, av_rescale_q);
    BIND(format, avio_alloc_context);
    BIND(format, avio_context_free);
    BIND(format, avformat_alloc_context);
    BIND(format, avformat_open_input);
    BIND(format, avformat_close_input);
    BIND(format, av_find_best_stream);
    BIND(format, av_read_frame);
    BIND(format, av_seek_frame);
    BIND(codec, avcodec_alloc_context3);
    BIND(codec, avcodec_free_context);
    BIND(codec, avcodec_parameters_to_context);
    BIND(codec, avcodec_open2);
    BIND(codec, av_packet_alloc);
    BIND(codec, av_packet_free);
    BIND(codec, av_packet_unref);
    BIND(codec, avcodec_send_packet);
    BIND(codec, avcodec_receive_frame);
    BIND(scale, sws_getContext);
    BIND(scale, sws_scale);
    BIND(scale, sws_freeContext);
#undef BIND
};

struct Image {
    int width = 0, height = 0;
    std::vector<uint32_t> bgra;
};

struct Input {
    Source source;
    using Clock = std::chrono::steady_clock;
    Clock::time_point deadline = Clock::now() + std::chrono::seconds(2);
    int remaining = 16 * 1024 * 1024;

    static int interrupt(void* opaque) {
        return Clock::now() >= static_cast<Input*>(opaque)->deadline;
    }

    static int read(void* opaque, uint8_t* data, int count) {
        auto& input = *static_cast<Input*>(opaque);
        if (interrupt(opaque) || !input.remaining) return AVERROR_EXIT;
        int limit = std::min(count, input.remaining);
        int got = input.source.read(data, limit);
        if (got < 0 || got > limit) return AVERROR(EIO);
        input.remaining -= got;
        return got ? got : AVERROR_EOF;
    }

    static int64_t seek(void* opaque, int64_t offset, int origin) {
        if (interrupt(opaque)) return AVERROR_EXIT;
        auto& source = static_cast<Input*>(opaque)->source;
        origin &= ~AVSEEK_FORCE;
        if (origin == AVSEEK_SIZE) return source.size();
        if (origin < SEEK_SET || origin > SEEK_END) return AVERROR(EINVAL);
        return source.seek(offset, origin);
    }
};

struct Decode {
    Media api;
    AVIOContext* io = nullptr;
    AVFormatContext* file = nullptr;
    AVCodecContext* decoder = nullptr;
    AVFrame* frame = nullptr;
    AVPacket* packet = nullptr;

    ~Decode() {
        api.av_packet_free(&packet);
        api.av_frame_free(&frame);
        api.avcodec_free_context(&decoder);
        api.avformat_close_input(&file);
        if (io) {
            api.av_free(io->buffer); // libavformat may replace the original buffer
            api.avio_context_free(&io);
        }
    }

    bool bitmap(int cx, AVStream* track, Image& image) {
        int w = frame->width, h = frame->height;
        if (w <= 0 || h <= 0 || w > 8192 || h > 8192 || int64_t(w) * h > 3840 * 2160) return false;
        AVRational sar = frame->sample_aspect_ratio;
        if (sar.num <= 0 || sar.den <= 0) sar = track->sample_aspect_ratio;
        double displayWidth = w;
        if (sar.num > 0 && sar.den > 0) displayWidth *= av_q2d(sar);
        double ratio = std::min(1.0, cx / std::max(displayWidth, double(h)));
        int width = std::max(1L, std::lround(displayWidth * ratio));
        int height = std::max(1L, std::lround(h * ratio));
        int turn = 0;
        auto params = track->codecpar;
        for (int i = 0; i < params->nb_coded_side_data; ++i) {
            const auto& item = params->coded_side_data[i];
            if (item.type == AV_PKT_DATA_DISPLAYMATRIX && item.size >= 9 * sizeof(int32_t)) {
                int32_t matrix[9];
                memcpy(matrix, item.data, sizeof(matrix));
                double angle = api.av_display_rotation_get(matrix);
                if (std::isfinite(angle)) turn = (4 - int(std::lround(angle / 90))) % 4;
            }
        }
        // Give SIMD paths aligned rows and tail padding, then pack into the OS bitmap.
        int pitch = (width + 15) & ~15;
        std::vector<uint32_t> pixels(pitch * height + 16);
        auto scaler = api.sws_getContext(w, h, static_cast<AVPixelFormat>(frame->format),
            width, height, AV_PIX_FMT_BGRA, SWS_BILINEAR, nullptr, nullptr, nullptr);
        if (!scaler) return false;
        uint8_t* dst[4] = {reinterpret_cast<uint8_t*>(pixels.data())};
        int strides[4] = {pitch * 4};
        int rows = api.sws_scale(scaler, frame->data, frame->linesize, 0, h, dst, strides);
        api.sws_freeContext(scaler);
        if (rows != height) return false;
        image.width = turn % 2 ? height : width;
        image.height = turn % 2 ? width : height;
        image.bgra.resize(width * height);
        for (int y = 0; y < height; ++y) {
            for (int x = 0; x < width; ++x) {
                int index = y * width + x;
                if (turn == 1) index = x * height + height - y - 1;
                if (turn == 2) index = width * height - 1 - index;
                if (turn == 3) index = (width - x - 1) * height + y;
                image.bgra[index] = pixels[y * pitch + x] | 0xff000000u;
            }
        }
        return true;
    }

    bool extract(Input& input, int cx, Image& result) {
        if (cx <= 0 || cx > 1024 || Input::seek(&input, 0, SEEK_SET) != 0) return false;
        constexpr int size = 32768;
        auto buffer = static_cast<uint8_t*>(api.av_malloc(size));
        if (!buffer) return false;
        io = api.avio_alloc_context(buffer, size, 0, &input, Input::read, nullptr, Input::seek);
        if (!io) {
            api.av_free(buffer);
            return false;
        }
        file = api.avformat_alloc_context();
        if (!file) return false;
        file->pb = io;
        file->flags |= AVFMT_FLAG_CUSTOM_IO;
        file->interrupt_callback = {Input::interrupt, &input};
        file->format_whitelist = api.av_strdup("mov,mp4,m4a,3gp,3g2,mj2,matroska,webm");
        file->protocol_whitelist = api.av_strdup("");
        if (!file->format_whitelist || !file->protocol_whitelist) return false;
        file->io_open = [](AVFormatContext*, AVIOContext**, const char*, int, AVDictionary**) {
            return AVERROR(EACCES); // never follow an external file or URL
        };
        file->max_streams = 32;
        file->format_probesize = 256 * 1024;
        if (api.avformat_open_input(&file, nullptr, nullptr, nullptr) < 0) return false;
        // MP4 and Matroska describe the tracks in their headers. Skip unbounded stream discovery.
        const AVCodec* codec = nullptr;
        int index = api.av_find_best_stream(file, AVMEDIA_TYPE_VIDEO, -1, -1, &codec, 0);
        if (index < 0 || !codec) return false;
        auto track = file->streams[index];
        if (track->disposition & AV_DISPOSITION_ATTACHED_PIC) return false;
        decoder = api.avcodec_alloc_context3(codec);
        frame = api.av_frame_alloc();
        packet = api.av_packet_alloc();
        if (!decoder || !packet || !frame) return false;
        if (api.avcodec_parameters_to_context(decoder, track->codecpar) < 0) return false;
        decoder->thread_count = 1;
        decoder->max_pixels = 4096 * 2304; // includes codec alignment
        if (api.avcodec_open2(decoder, codec, nullptr) < 0) return false;
        // Use the same timestamp policy as iris-core/player/preview.rs for known durations.
        // Before stream discovery MP4 can expose duration only on the video track,
        // while WebM may carry it only on the container. Seek in video time units.
        AVRational tb = track->time_base;
        if (tb.num <= 0 || tb.den <= 0) return false;
        double seconds = track->duration > 0 ? double(track->duration) * av_q2d(tb)
                                             : double(file->duration) / AV_TIME_BASE;
        int64_t target = AV_NOPTS_VALUE;
        if (seconds > 0.5) {
            double time = std::min(std::clamp(seconds * 0.1, 1.0, 30.0), seconds / 2);
            int64_t start = track->start_time == AV_NOPTS_VALUE ? 0 : track->start_time;
            int64_t delta = api.av_rescale_q(int64_t(time * AV_TIME_BASE), AVRational{1, AV_TIME_BASE}, tb);
            if (delta < 0 || start > INT64_MAX - delta) return false;
            target = start + delta;
            if (api.av_seek_frame(file, index, target, AVSEEK_FLAG_BACKWARD) < 0) return false;
        }
        int videoPackets = 0;
        for (int n = 0; n < 512 && !Input::interrupt(&input); ++n) {
            int rc = api.av_read_frame(file, packet);
            if (rc < 0 && rc != AVERROR_EOF) return false;
            bool eof = rc == AVERROR_EOF;
            bool video = eof || packet->stream_index == index;
            if (video && !eof && ++videoPackets > 128) return false;
            if (video) rc = api.avcodec_send_packet(decoder, eof ? nullptr : packet);
            api.av_packet_unref(packet);
            if (!video) continue;
            if (rc < 0) return false;
            // A backward seek lands on a keyframe, sometimes the black opening frame.
            // Drain delayed output as well, without reading beyond the packet/time budget.
            while (!Input::interrupt(&input)) {
                rc = api.avcodec_receive_frame(decoder, frame);
                if (rc == AVERROR(EAGAIN) && !eof) break;
                if (rc < 0) return false;
                int64_t pts = frame->best_effort_timestamp;
                if (target == AV_NOPTS_VALUE || pts == AV_NOPTS_VALUE || pts >= target)
                    return bitmap(cx, track, result);
            }
        }
        return false;
    }
};
} // namespace iris
