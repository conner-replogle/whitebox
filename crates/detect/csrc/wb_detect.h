#ifndef WB_DETECT_H
#define WB_DETECT_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct wb_detector wb_detector;

typedef struct {
    float x1; /* normalized 0..1 */
    float y1;
    float x2;
    float y2;
    int32_t coco_class;
    float score;
} wb_raw_det;

/* Open YOLO11n INT8 from .param and .bin files (`input_size`: long-side pixels, e.g. 320 -> 320x192 for 16:9).
 * Returns NULL on error. */
wb_detector* wb_detector_open(const char* param_path, const char* bin_path, int input_size);

/* Free detector resources. Safe to pass NULL. */
void wb_detector_close(wb_detector* det);

/* Run detection on an NV12 frame (width*height Y + width*height/2 interleaved UV).
 * Writes up to `max_out` raw detections (before NMS) with score >= min_thresh.
 * Returns number of detections written, or negative on error. */
int wb_detector_run_nv12(
    wb_detector* det,
    const uint8_t* nv12,
    int width,
    int height,
    float min_thresh,
    wb_raw_det* out,
    int max_out
);

#ifdef __cplusplus
}
#endif

#endif /* WB_DETECT_H */
