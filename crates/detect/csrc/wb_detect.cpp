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

/* Inverse sigmoid: threshold raw logits before computing expf on every cell. */
static inline float logit_of(float p) {
    if (p <= 1e-6f) return -14.0f;
    if (p >= 1.0f - 1e-6f) return 14.0f;
    return logf(p / (1.0f - p));
}

/* Distribution Focal Loss (16 bins) expectation for one box side. */
static inline float dfl_expect16(const float* p) {
    float mx = p[0];
    for (int i = 1; i < 16; i++) {
        if (p[i] > mx) mx = p[i];
    }
    float sum = 0.0f;
    float acc = 0.0f;
    for (int i = 0; i < 16; i++) {
        float e = expf(p[i] - mx);
        sum += e;
        acc += e * (float)i;
    }
    return acc / (sum + 1e-9f);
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
    d->net.opt.use_packing_layout = true;
    d->net.opt.use_fp16_packed = false;
    d->net.opt.use_fp16_storage = false;
    d->net.opt.use_fp16_arithmetic = false;
    d->net.opt.use_bf16_storage = false;
    d->net.opt.use_int8_inference = true;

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

    /* Aspect-preserving rectangular letterbox rounded up to stride 32:
     * 640x360 (16:9) with input_size=320 -> nw=320, nh=180 -> padded to 320x192
     * (6 px gray border top & bottom). Same pixel density as 320x320 letterbox,
     * zero aspect distortion, and 40% faster! */
    float scale = (float)det->input_size / (float)(width > height ? width : height);
    int nw = (int)roundf((float)width * scale);
    int nh = (int)roundf((float)height * scale);
    if (nw < 32) nw = 32;
    if (nh < 32) nh = 32;
    int tw = (nw + 31) & ~31;
    int th = (nh + 31) & ~31;
    int pad_left = (tw - nw) / 2;
    int pad_right = tw - nw - pad_left;
    int pad_top = (th - nh) / 2;
    int pad_bottom = th - nh - pad_top;

    ncnn::Mat resized = ncnn::Mat::from_pixels_resize(
        det->rgb_buf,
        ncnn::Mat::PIXEL_RGB,
        width,
        height,
        nw,
        nh
    );
    ncnn::Mat in;
    if (pad_top || pad_bottom || pad_left || pad_right) {
        ncnn::copy_make_border(
            resized,
            in,
            pad_top,
            pad_bottom,
            pad_left,
            pad_right,
            ncnn::BORDER_CONSTANT,
            114.0f
        );
    } else {
        in = resized;
    }
    const float norm_vals[3] = {1.0f / 255.0f, 1.0f / 255.0f, 1.0f / 255.0f};
    in.substract_mean_normalize(nullptr, norm_vals);

    ncnn::Extractor ex = det->net.create_extractor();
    if (ex.input("in0", in) != 0) return -3;
    ncnn::Mat feat;
    if (ex.extract("out0", feat) != 0) return -4;

    if (feat.w < 65 || feat.h <= 0) return -5;
    int num_classes = feat.w - 64;
    float min_logit = logit_of(min_thresh);
    const int strides[3] = {8, 16, 32};
    int idx = 0;
    int count = 0;

    for (int s = 0; s < 3; s++) {
        int st = strides[s];
        int gw = tw / st;
        int gh = th / st;
        for (int y = 0; y < gh; y++) {
            for (int x = 0; x < gw; x++, idx++) {
                if (idx >= feat.h) break;
                const float* row = feat.row(idx);

                int best_c = 0;
                float best_logit = -1e9f;
                for (int c = 0; c < num_classes; c++) {
                    float v = row[64 + c];
                    if (v > best_logit) {
                        best_logit = v;
                        best_c = c;
                    }
                }
                if (best_logit < min_logit) continue;
                float score = fast_sigmoid(best_logit);
                if (score < min_thresh) continue;
                if (count >= max_out) continue;

                float l = dfl_expect16(row + 0) * (float)st;
                float t = dfl_expect16(row + 16) * (float)st;
                float r = dfl_expect16(row + 32) * (float)st;
                float b = dfl_expect16(row + 48) * (float)st;

                float cx = ((float)x + 0.5f) * (float)st;
                float cy = ((float)y + 0.5f) * (float)st;
                float x1 = (cx - l - (float)pad_left) / (float)nw;
                float y1 = (cy - t - (float)pad_top) / (float)nh;
                float x2 = (cx + r - (float)pad_left) / (float)nw;
                float y2 = (cy + b - (float)pad_top) / (float)nh;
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
    }
    return count;
}
