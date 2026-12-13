#pragma once
#include <dxgi1_2.h>

namespace desktop_frame {
inline constexpr const char* reopenReason(HRESULT hr) {
    switch (hr) {
        case DXGI_ERROR_ACCESS_LOST: return "DXGI_ERROR_ACCESS_LOST";
        case DXGI_ERROR_INVALID_CALL: return "DXGI_ERROR_INVALID_CALL";
        default: return nullptr;
    }
}

struct Result {
    int result;
    HRESULT release;
};

// Call only after successful acquisition. Keep the original exception on
// encode failure, but never leak the lease or attempt a second release.
template<class Output, class Consume>
Result consume(Output& output, Consume work) {
    int result;
    try {
        result = work();
    } catch (...) {
        output.ReleaseFrame();
        throw;
    }
    return {result, output.ReleaseFrame()};
}
}
