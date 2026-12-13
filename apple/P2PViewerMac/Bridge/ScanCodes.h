#pragma once
#include <stdint.h>

// Apple physical key positions to Windows set 1. Command maps to Ctrl,
// physical Control to Windows, Option to Alt. Escape stays local.
static inline uint16_t pv_scan(uint16_t code) {
    static const uint16_t map[128] = {
        [0]=0x1e,[1]=0x1f,[2]=0x20,[3]=0x21,[4]=0x23,[5]=0x22,[6]=0x2c,
        [7]=0x2d,[8]=0x2e,[9]=0x2f,[10]=0x56,[11]=0x30,[12]=0x10,
        [13]=0x11,[14]=0x12,[15]=0x13,[16]=0x15,[17]=0x14,[18]=2,[19]=3,
        [20]=4,[21]=5,[22]=7,[23]=6,[24]=13,[25]=10,[26]=8,[27]=12,
        [28]=9,[29]=11,[30]=27,[31]=24,[32]=22,[33]=26,[34]=23,[35]=25,
        [36]=28,[37]=38,[38]=36,[39]=40,[40]=37,[41]=39,[42]=43,[43]=51,
        [44]=53,[45]=49,[46]=50,[47]=52,[48]=15,[49]=57,[50]=41,[51]=14,
        [54]=0xe01d,[55]=29,[56]=42,[58]=56,[59]=0xe05b,[60]=54,
        [61]=0xe038,[62]=0xe05c,[65]=83,[67]=55,[69]=78,[71]=69,
        [75]=0xe035,[76]=0xe01c,[78]=74,[82]=82,[83]=79,[84]=80,[85]=81,
        [86]=75,[87]=76,[88]=77,[89]=71,[91]=72,[92]=73,[96]=63,[97]=64,
        [98]=65,[99]=61,[100]=66,[101]=67,[103]=87,[109]=68,[111]=88,
        [115]=0xe047,[116]=0xe049,[117]=0xe053,[118]=62,[119]=0xe04f,
        [120]=60,[121]=0xe051,[122]=59,[123]=0xe04b,[124]=0xe04d,
        [125]=0xe050,[126]=0xe048
    };
    return code < 128 ? map[code] : 0;
}

#include <math.h>

static inline uint16_t pv_mapped_scan(uint16_t code, int windows) {
    if (windows) {
        switch (code) {
            case 54: return 0xe05c;
            case 55: return 0xe05b;
            case 59: return 0x1d;
            case 62: return 0xe01d;
        }
    }
    return pv_scan(code);
}

static inline int32_t pv_scroll(double delta, int precise) {
    if (!isfinite(delta)) return 0;
    double scaled = delta * (precise ? 4 : 120);
    return (int32_t)lround(fmax(-12000.0, fmin(12000.0, scaled)));
}

// Retain subpixel motion from trackpads until it adds up to a whole count.
static inline uint16_t pv_motion(uint16_t total, double delta, double *fraction) {
    if (!isfinite(delta)) return total;
    double sum = *fraction + fmax(-32767.0, fmin(32767.0, delta));
    int32_t whole = (int32_t)sum;
    *fraction = sum - whole;
    return (uint16_t)(total + whole);
}

// Map Cocoa points into the video viewport, excluding letterbox bars.
// Coordinate scaling is independent of the display's backing scale.
static inline int pv_point(double px, double py, double width, double height,
                           double aspect, int flipped, uint16_t *x, uint16_t *y) {
    if (!isfinite(px) || !isfinite(py) || !isfinite(aspect) || !isfinite(width) ||
        !isfinite(height) || width <= 0 || height <= 0 || aspect <= 0) return 0;
    double w = fmin(width, height * aspect), h = w / aspect;
    double left = (width - w) * 0.5, bottom = (height - h) * 0.5;
    if (w <= 0 || h <= 0 || px < left || px >= left + w ||
        py < bottom || py >= bottom + h) return 0;
    double v = (py - bottom) / h;
    *x = (uint16_t)lround((px - left) / w * 65535);
    *y = (uint16_t)lround((flipped ? v : 1.0 - v) * 65535);
    return 1;
}

// Swallow a matching key-up even if Command was released before the key.
static inline int pv_shortcut(uint64_t *held, int64_t key, int down, int command) {
    if (key != 48 && key != 49 && key != 50) return 0;
    uint64_t bit = UINT64_C(1) << key;
    if (down) {
        if (!command) return 0;
        *held |= bit;
    } else {
        if (!(*held & bit)) return 0;
        *held &= ~bit;
    }
    return 1;
}
