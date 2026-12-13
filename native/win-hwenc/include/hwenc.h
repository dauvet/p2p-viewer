#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct HwEncContext HwEncContext;
// Single-threaded. Diagnostic strings are valid until the next call on this thread.
const char* hw_error(void);
// pattern: 0 desktop, 1 synthetic 1080p, 2 synthetic 1440p, 3 detailed 1440p test. au_bytes: 0 uses driver defaults.
HwEncContext* hw_open(uint32_t fps, uint32_t mbps, int hevc, int pattern, int adaptive_gop, uint32_t au_bytes);
typedef struct HwStats {
    uint32_t width, height, fps, pointer_only, merged, timeouts;
    int32_t left, top, right, bottom;
} HwStats;
HwStats hw_stats(const HwEncContext*);
// Recreate the same output after access loss. 1 replaced *ctx, 0 retry, -1 fatal.
int hw_reopen(HwEncContext** ctx, uint32_t mbps);
#define HW_REOPEN_REQUIRED (-2)
// HW_REOPEN_REQUIRED means the frame acquisition or release invalidated duplication.
// 2 means pointer only (lease released), 1 encoded, 0 timeout, -1 error. Compressed bytes valid until next call.
int hw_next(HwEncContext*, int idr, uint32_t mbps, uint32_t wait_ms, const uint8_t** data, uint32_t* len, uint32_t* encode_us);
void hw_close(HwEncContext*);
#ifdef __cplusplus
}
#endif
