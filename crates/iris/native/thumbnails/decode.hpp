// The two native hosts provide a seekable stream and load their own signed media runtime.
// No file name enters FFmpeg. The only permitted input is the caller's stream.
#pragma once
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

extern "C" {
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/display.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>
}

namespace iris {
inline constexpr int kMaxThumbnailSize = 1024;
inline constexpr int kMaxFrameSide = 8192;
inline constexpr int64_t kMaxPixels = 4096LL * 2304;
inline constexpr int kMaxReadBytes = 32 * 1024 * 1024;
inline constexpr int kMaxPackets = 1024;
inline constexpr int kMaxVideoPackets = 320;
inline constexpr int kMaxDecodeErrors = 16;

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
    BIND(util, av_frame_unref);
    BIND(util, av_frame_move_ref);
    BIND(util, av_pix_fmt_desc_get);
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
    int remaining = kMaxReadBytes;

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
    AVFrame* best = nullptr;
    AVPacket* packet = nullptr;

    ~Decode() {
        api.av_packet_free(&packet);
        api.av_frame_free(&best);
        api.av_frame_free(&frame);
        api.avcodec_free_context(&decoder);
        api.avformat_close_input(&file);
        if (io) {
            api.av_free(io->buffer); // libavformat may replace the original buffer
            api.avio_context_free(&io);
        }
    }

    static bool validFrame(const AVFrame* f) {
        return f && f->width > 0 && f->height > 0 &&
               f->width <= kMaxFrameSide && f->height <= kMaxFrameSide &&
               int64_t(f->width) * f->height <= kMaxPixels;
    }

    bool isBlackFrame(const AVFrame* f) const {
        if (!validFrame(f)) return false;
        const auto* desc = api.av_pix_fmt_desc_get(static_cast<AVPixelFormat>(f->format));
        constexpr uint64_t unsupported = AV_PIX_FMT_FLAG_HWACCEL | AV_PIX_FMT_FLAG_BITSTREAM |
                                         AV_PIX_FMT_FLAG_PAL | AV_PIX_FMT_FLAG_BAYER |
                                         AV_PIX_FMT_FLAG_FLOAT | AV_PIX_FMT_FLAG_XYZ;
        if (!desc || (desc->flags & unsupported) || desc->nb_components == 0) return false;

        const bool isRgb = (desc->flags & AV_PIX_FMT_FLAG_RGB) != 0;
        const bool hasChroma = !isRgb && desc->nb_components >= 3;
        const int cw = std::max(1, (f->width + (1 << desc->log2_chroma_w) - 1) >> desc->log2_chroma_w);
        const int ch = std::max(1, (f->height + (1 << desc->log2_chroma_h) - 1) >> desc->log2_chroma_h);

        auto readSample = [&](int compIdx, int x, int y, int planeW) -> int {
            const auto& c = desc->comp[compIdx];
            if (c.plane < 0 || c.plane >= AV_NUM_DATA_POINTERS || !f->data[c.plane]) return -1;
            if (c.depth < 8 || c.depth > 16) return -1;
            const int elemBytes = (c.depth == 8 && c.shift == 0)
                                      ? 1
                                      : ((c.depth + c.shift <= 16) ? 2 : 0);
            if (!elemBytes || c.offset < 0 || c.step < elemBytes || c.offset > c.step - elemBytes)
                return -1;
            const int64_t lineBytes = std::abs(int64_t(f->linesize[c.plane]));
            const int64_t minLine = int64_t(planeW - 1) * c.step + c.offset + elemBytes;
            if (lineBytes < minLine) return -1;
            const uint8_t* row = f->data[c.plane] + static_cast<ptrdiff_t>(y) * f->linesize[c.plane];
            const uint8_t* p = row + static_cast<ptrdiff_t>(x) * c.step + c.offset;
            uint32_t raw = 0;
            if (elemBytes == 1) {
                raw = p[0];
            } else {
                raw = (desc->flags & AV_PIX_FMT_FLAG_BE)
                          ? ((uint32_t(p[0]) << 8) | uint32_t(p[1]))
                          : (uint32_t(p[0]) | (uint32_t(p[1]) << 8));
                raw = (raw >> c.shift) & ((1u << c.depth) - 1u);
            }
            return static_cast<int>((raw * 255u) / ((1u << c.depth) - 1u));
        };

        constexpr int kGrid = 8;
        for (int r = 0; r < kGrid; ++r) {
            const int y = (f->height * (2 * r + 1)) / (2 * kGrid);
            const int cy = std::min(ch - 1, y >> desc->log2_chroma_h);
            for (int c = 0; c < kGrid; ++c) {
                const int x = (f->width * (2 * c + 1)) / (2 * kGrid);
                if (isRgb) {
                    if (desc->nb_components < 3) return false;
                    int rVal = readSample(0, x, y, f->width);
                    int gVal = readSample(1, x, y, f->width);
                    int bVal = readSample(2, x, y, f->width);
                    if (rVal < 0 || gVal < 0 || bVal < 0) return false;
                    if (rVal > 20 || gVal > 20 || bVal > 20) return false;
                } else {
                    int luma = readSample(0, x, y, f->width);
                    if (luma < 0) return false;
                    if (luma > 24) return false;
                    if (hasChroma) {
                        const int cxPos = std::min(cw - 1, x >> desc->log2_chroma_w);
                        int u = readSample(1, cxPos, cy, cw);
                        int v = readSample(2, cxPos, cy, cw);
                        if (u < 0 || v < 0) return false;
                        if (std::abs(u - 128) > 12 || std::abs(v - 128) > 12) return false;
                    }
                }
            }
        }
        return true;
    }

    bool bitmap(const AVFrame* source, int cx, AVStream* track, Image& image) {
        if (!validFrame(source)) return false;
        const int w = source->width, h = source->height;
        AVRational sar = source->sample_aspect_ratio;
        if (sar.num <= 0 || sar.den <= 0) sar = track->sample_aspect_ratio;
        double displayWidth = w;
        if (sar.num > 0 && sar.den > 0) displayWidth *= av_q2d(sar);
        double ratio = std::min(1.0, cx / std::max(displayWidth, double(h)));
        int width = std::clamp<int>(static_cast<int>(std::lround(displayWidth * ratio)), 1, cx);
        int height = std::clamp<int>(static_cast<int>(std::lround(h * ratio)), 1, cx);
        int turn = 0;
        auto params = track->codecpar;
        for (int i = 0; i < params->nb_coded_side_data; ++i) {
            const auto& item = params->coded_side_data[i];
            if (item.type == AV_PKT_DATA_DISPLAYMATRIX && item.size >= 9 * sizeof(int32_t)) {
                int32_t matrix[9];
                memcpy(matrix, item.data, sizeof(matrix));
                double angle = api.av_display_rotation_get(matrix);
                if (std::isfinite(angle)) {
                    int turns = static_cast<int>(std::lround(angle / 90.0));
                    turn = ((4 - turns) % 4 + 4) % 4;
                }
            }
        }
        // Give SIMD paths aligned rows and tail padding, then pack into the OS bitmap.
        int pitch = (width + 15) & ~15;
        std::vector<uint32_t> pixels(pitch * height + 16);
        auto scaler = api.sws_getContext(w, h, static_cast<AVPixelFormat>(source->format),
            width, height, AV_PIX_FMT_BGRA, SWS_BILINEAR, nullptr, nullptr, nullptr);
        if (!scaler) return false;
        uint8_t* dst[4] = {reinterpret_cast<uint8_t*>(pixels.data())};
        int strides[4] = {pitch * 4};
        int rows = api.sws_scale(scaler, source->data, source->linesize, 0, h, dst, strides);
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
        if (cx <= 0 || Input::seek(&input, 0, SEEK_SET) != 0) return false;
        cx = std::min(cx, kMaxThumbnailSize);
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
        // Ignore audio, subtitle and data streams so demuxers skip their chunks and packet counts.
        for (unsigned i = 0; i < file->nb_streams; ++i) {
            if (static_cast<int>(i) != index) file->streams[i]->discard = AVDISCARD_ALL;
        }
        decoder = api.avcodec_alloc_context3(codec);
        frame = api.av_frame_alloc();
        best = api.av_frame_alloc();
        packet = api.av_packet_alloc();
        if (!decoder || !packet || !frame || !best) return false;
        if (api.avcodec_parameters_to_context(decoder, track->codecpar) < 0) return false;
        decoder->thread_count = 1;
        decoder->max_pixels = kMaxPixels;
        if (api.avcodec_open2(decoder, codec, nullptr) < 0) return false;
        // Use the same timestamp policy as iris-core/player/preview.rs for known durations.
        // Before stream discovery MP4 can expose duration only on the video track,
        // while WebM may carry it only on the container. Seek in video time units.
        AVRational tb = track->time_base;
        if (tb.num <= 0 || tb.den <= 0) return false;
        double seconds = track->duration > 0 ? double(track->duration) * av_q2d(tb)
                       : file->duration > 0  ? double(file->duration) / AV_TIME_BASE
                                             : 0.0;
        int64_t target = AV_NOPTS_VALUE;
        if (std::isfinite(seconds) && seconds > 0.5) {
            double time = std::min(std::clamp(seconds * 0.1, 1.0, 30.0), seconds / 2);
            int64_t start = track->start_time == AV_NOPTS_VALUE ? 0 : track->start_time;
            int64_t delta = api.av_rescale_q(int64_t(time * AV_TIME_BASE), AVRational{1, AV_TIME_BASE}, tb);
            if (delta >= 0 && start <= INT64_MAX - delta) {
                int64_t seekTarget = start + delta;
                if (api.av_seek_frame(file, index, seekTarget, AVSEEK_FLAG_BACKWARD) >= 0) {
                    target = seekTarget;
                }
            }
        }

        bool hasBest = false;
        bool bestNonBlack = false;
        bool done = false;
        bool draining = false;
        int videoPackets = 0;
        int decodeErrors = 0;
        int noTargetFrames = 0;

        auto considerFrame = [&]() {
            if (!validFrame(frame)) {
                api.av_frame_unref(frame);
                return;
            }
            const int64_t pts = frame->best_effort_timestamp;
            const bool nonBlack = !isBlackFrame(frame);
            if (!hasBest || nonBlack || !bestNonBlack) {
                api.av_frame_unref(best);
                api.av_frame_move_ref(best, frame);
                hasBest = true;
                bestNonBlack = nonBlack;
            } else {
                api.av_frame_unref(frame);
            }
            if (target == AV_NOPTS_VALUE) {
                if (bestNonBlack || ++noTargetFrames >= 16) done = true;
            } else if (pts == AV_NOPTS_VALUE || pts >= target) {
                done = true;
            }
        };

        auto drain = [&]() {
            while (!done && !Input::interrupt(&input)) {
                int rc = api.avcodec_receive_frame(decoder, frame);
                if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) break;
                if (rc < 0) {
                    if (++decodeErrors > kMaxDecodeErrors) break;
                    continue;
                }
                considerFrame();
            }
        };

        // A backward seek lands on the preceding keyframe. Skip non-reference frames until
        // reaching target, and retain the best decoded frame (preferring non-black) if any
        // packet, byte, or time budget expires before target.
        for (int n = 0; n < kMaxPackets && !done && decodeErrors <= kMaxDecodeErrors && !Input::interrupt(&input); ++n) {
            int rc = api.av_read_frame(file, packet);
            if (rc == AVERROR_EOF) {
                decoder->skip_frame = AVDISCARD_DEFAULT;
                if (api.avcodec_send_packet(decoder, nullptr) >= 0) {
                    draining = true;
                    drain();
                }
                break;
            }
            if (rc < 0) break;
            if (packet->stream_index != index) {
                api.av_packet_unref(packet);
                continue;
            }
            if (++videoPackets > kMaxVideoPackets) {
                api.av_packet_unref(packet);
                break;
            }
            if (target != AV_NOPTS_VALUE && packet->pts != AV_NOPTS_VALUE && packet->pts < target)
                decoder->skip_frame = AVDISCARD_NONREF;
            else
                decoder->skip_frame = AVDISCARD_DEFAULT;
            rc = api.avcodec_send_packet(decoder, packet);
            api.av_packet_unref(packet);
            if (rc < 0) {
                if (rc == AVERROR(ENOMEM) || ++decodeErrors > kMaxDecodeErrors) break;
                continue;
            }
            drain();
        }
        if (!done && !draining && (!hasBest || !bestNonBlack) && !Input::interrupt(&input)) {
            decoder->skip_frame = AVDISCARD_DEFAULT;
            if (api.avcodec_send_packet(decoder, nullptr) >= 0) drain();
        }
        return hasBest && bitmap(best, cx, track, result);
    }
};
} // namespace iris
