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
