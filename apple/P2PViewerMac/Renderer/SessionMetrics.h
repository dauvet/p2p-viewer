#pragma once

#include <math.h>
#include <stdint.h>

// One per connection. Last bin includes every sample at or above 100 ms.
enum { PVOverflow = 1000 };
typedef struct {
    uint64_t count, bins[PVOverflow + 1];
    double first, last;
} PVSessionMetrics;

static inline void pv_record(PVSessionMetrics *s, double received, double shown) {
    if (!isfinite(received) || !isfinite(shown) || received <= 0 || shown < received) return;
    if (!s->count || shown < s->first) s->first = shown;
    if (!s->count || shown > s->last) s->last = shown;
    double ticks = (shown - received) * 10000.0;
    s->bins[ticks >= PVOverflow ? PVOverflow : (unsigned)ticks]++;
    s->count++;
}

static inline double pv_fps(const PVSessionMetrics *s) {
    return s->last > s->first ? (s->count - 1) / (s->last - s->first) : 0;
}

// Lower edge of the nearest-rank bin. Call with a nonempty sample and 1..100.
static inline unsigned pv_percentile(const PVSessionMetrics *s, unsigned percent) {
    uint64_t rank = (s->count * percent + 99) / 100;
    for (unsigned i = 0; i < PVOverflow; ++i) {
        if (rank <= s->bins[i]) return i;
        rank -= s->bins[i];
    }
    return PVOverflow;
}
