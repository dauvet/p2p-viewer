#include "../P2PViewerMac/Renderer/SessionMetrics.h"
#include "../P2PViewerMac/Bridge/ScanCodes.h"
#include <assert.h>

int main(void) {
    assert(pv_scan(0) == 0x1e && pv_scan(55) == 0x1d);
    assert(pv_scan(123) == 0xe04b && pv_scan(117) == 0xe053);
    assert(!pv_scan(53) && !pv_scan(65535));
    assert(pv_mapped_scan(55, 0) == 29 && pv_mapped_scan(55, 1) == 0xe05b);
    assert(pv_mapped_scan(62, 1) == 0xe01d && pv_mapped_scan(8, 1) == 46);
    assert(pv_scroll(1, 0) == 120 && pv_scroll(-0.5, 1) == -2);
    assert(pv_scroll(1e100, 0) == 12000 && pv_scroll(NAN, 1) == 0);
    double remainder = 0;
    assert(pv_motion(0, -0.5, &remainder) == 0);
    assert(pv_motion(0, -0.5, &remainder) == 65535);
    assert(pv_motion(65535, 2, &remainder) == 1);
    uint16_t x, y;
    assert(pv_point(800, 500, 1600, 1000, 16.0/9, 0, &x, &y));
    assert(x == 32768 && y == 32768);
    assert(!pv_point(0, 49, 1600, 1000, 16.0/9, 0, &x, &y));
    assert(pv_point(0, 50, 1600, 1000, 16.0/9, 0, &x, &y));
    assert(x == 0 && y == 65535);
    assert(pv_point(0, 50, 1600, 1000, 16.0/9, 1, &x, &y) && y == 0);
    assert(!pv_point(1600, 50, 1600, 1000, 16.0/9, 0, &x, &y));
    assert(!pv_point(99, 90, 1000, 600, 4.0/3, 0, &x, &y));
    assert(pv_point(100, 300, 1000, 600, 4.0/3, 0, &x, &y) && x == 0);
    assert(!pv_point(100, 90, 0, 0, NAN, 0, &x, &y));
    assert(pv_mapped_scan(54, 0) == 0xe01d && pv_mapped_scan(54, 1) == 0xe05c);
    assert(pv_mapped_scan(59, 0) == 0xe05b && pv_mapped_scan(59, 1) == 29);
    uint64_t held = 0;
    for (int key = 48; key <= 50; ++key) {
        assert(!pv_shortcut(&held, key, 1, 0));
        assert(pv_shortcut(&held, key, 1, 1));
        assert(pv_shortcut(&held, key, 0, 0));
        assert(!pv_shortcut(&held, key, 0, 1));
    }
    assert(!pv_shortcut(&held, 53, 1, 1) && !pv_shortcut(&held, -1, 1, 1));
    assert(!held);
    PVSessionMetrics s = {0};
    pv_record(&s, 1, 0);
    pv_record(&s, 1, NAN);
    assert(!s.count && pv_fps(&s) == 0);
    pv_record(&s, 1, 1.125);
    assert(pv_fps(&s) == 0 && pv_percentile(&s, 95) == PVOverflow);
    for (int hz = 60; hz <= 120; hz += 60) {
        PVSessionMetrics run = {0};
        // Reverse delivery, exactly 50% fast, 45% slow and 5% overflow.
        for (int i = hz - 1; i >= 0; --i) {
            double shown = 5.0 + (double)i / hz;
            double ms = i < hz / 2 ? 4.35 : i < hz * 95 / 100 ? 9.25 : 200;
            pv_record(&run, shown - ms / 1000, shown);
        }
        assert(fabs(pv_fps(&run) - hz) < 1e-6);
        assert(pv_percentile(&run, 50) == 43);
        assert(pv_percentile(&run, 95) == 92);
        assert(pv_percentile(&run, 99) == PVOverflow);
    }
    return 0;
}
