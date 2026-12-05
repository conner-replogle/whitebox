#include "wb_detect.h"

#include <math.h>
#include <stdlib.h>
#include <string.h>

#include "net.h"

struct wb_detector {
    ncnn::UnlockedPoolAllocator blob_alloc;
    ncnn::UnlockedPoolAllocator ws_alloc;
    ncnn::Net net;
    int input_size;
    uint8_t* rgb_buf;
    size_t rgb_cap;
};

static inline float fast_sigmoid(float x) {
    return 1.0f / (1.0f + expf(-x));
}

static inline float fast_tanh(float x) {
    return 2.0f / (1.0f + expf(-2.0f * x)) - 1.0f;
}

extern "C" wb_detector* wb_detector_open(const char* param_path, const char* bin_path, int input_size) {
    if (!param_path || !bin_path || input_size < 64 || input_size > 640) {
        return nullptr;
    }
    wb_detector* d = new (std::nothrow) wb_detector();
    if (!d) return nullptr;

    d->input_size = input_size;
    d->rgb_buf = nullptr;
    d->rgb_cap = 0;

    d->blob_alloc.set_size_compare_ratio(0.f);
    d->ws_alloc.set_size_compare_ratio(0.f);

    d->net.opt.num_threads = 1;
    d->net.opt.lightmode = true;
    d->net.opt.blob_allocator = &d->blob_alloc;
    d->net.opt.workspace_allocator = &d->ws_alloc;
    d->net.opt.use_fp16_packed = false;
    d->net.opt.use_fp16_storage = false;
    d->net.opt.use_fp16_arithmetic = false;
    d->net.opt.use_bf16_storage = false;
    d->net.opt.use_int8_inference = false;

    if (d->net.load_param(param_path) != 0 || d->net.load_model(bin_path) != 0) {
        delete d;
        return nullptr;
    }
    return d;
}

extern "C" void wb_detector_close(wb_detector* det) {
    if (!det) return;
    free(det->rgb_buf);
    delete det;
}

extern "C" int wb_detector_run_nv12(
    wb_detector* det,
    const uint8_t* nv12,
    int width,
    int height,
    float min_thresh,
    wb_raw_det* out,
    int max_out
) {
    if (!det || !nv12 || !out || max_out <= 0 || width <= 0 || height <= 0 || (width & 1) || (height & 1)) {
        return -1;
    }

    size_t need = (size_t)width * (size_t)height * 3;
    if (need > det->rgb_cap) {
        uint8_t* nb = (uint8_t*)realloc(det->rgb_buf, need);
        if (!nb) return -2;
        det->rgb_buf = nb;
        det->rgb_cap = need;
    }

    ncnn::yuv420sp2rgb_nv12(nv12, width, height, det->rgb_buf);
    ncnn::Mat in = ncnn::Mat::from_pixels_resize(
        det->rgb_buf,
        ncnn::Mat::PIXEL_RGB2BGR,
        width,
        height,
        det->input_size,
        det->input_size
    );
    const float norm_vals[3] = {1.0f / 255.0f, 1.0f / 255.0f, 1.0f / 255.0f};
    in.substract_mean_normalize(nullptr, norm_vals);

    ncnn::Extractor ex = det->net.create_extractor();
    if (ex.input("input.1", in) != 0) return -3;
    ncnn::Mat feat;
    if (ex.extract("758", feat) != 0) return -4;

    if (feat.c < 6 || feat.h <= 0 || feat.w <= 0) return -5;
    int num_classes = feat.c - 5;
    int plane = feat.h * feat.w;
    int count = 0;

    for (int h = 0; h < feat.h; h++) {
        for (int w = 0; w < feat.w; w++) {
            int idx = h * feat.w + w;
            float obj = feat[idx];
            if (obj <= 0.05f) continue;

            int best_c = 0;
            float best_p = 0.0f;
            for (int c = 0; c < num_classes; c++) {
                float p = feat[(5 + c) * plane + idx];
                if (p > best_p) {
                    best_p = p;
                    best_c = c;
                }
            }
            if (best_p <= 0.0f) continue;
            float score = powf(best_p, 0.4f) * powf(obj, 0.6f);
            if (score < min_thresh) continue;

            if (count >= max_out) continue;

            float xo = fast_tanh(feat[1 * plane + idx]);
            float yo = fast_tanh(feat[2 * plane + idx]);
            float bw = fast_sigmoid(feat[3 * plane + idx]);
            float bh = fast_sigmoid(feat[4 * plane + idx]);

            float cx = (w + xo) / (float)feat.w;
            float cy = (h + yo) / (float)feat.h;
            float x1 = cx - bw * 0.5f;
            float y1 = cy - bh * 0.5f;
            float x2 = cx + bw * 0.5f;
            float y2 = cy + bh * 0.5f;
            if (x1 < 0.0f) x1 = 0.0f;
            if (y1 < 0.0f) y1 = 0.0f;
            if (x2 > 1.0f) x2 = 1.0f;
            if (y2 > 1.0f) y2 = 1.0f;

            out[count].x1 = x1;
            out[count].y1 = y1;
            out[count].x2 = x2;
            out[count].y2 = y2;
            out[count].coco_class = best_c;
            out[count].score = score;
            count++;
        }
    }
    return count;
}
