// From a Visual Studio developer shell:
// cl /EHsc /std:c++20 native/win-hwenc/tests/desktop_frame.cpp
#include "../src/desktop_frame.h"
#include <cassert>

static_assert(desktop_frame::reopenReason(DXGI_ERROR_INVALID_CALL) != nullptr);
static_assert(desktop_frame::reopenReason(DXGI_ERROR_ACCESS_LOST) != nullptr);
static_assert(desktop_frame::reopenReason(DXGI_ERROR_WAIT_TIMEOUT) == nullptr);
static_assert(desktop_frame::reopenReason(E_ACCESSDENIED) == nullptr);
static_assert(desktop_frame::reopenReason(DXGI_ERROR_DEVICE_REMOVED) == nullptr);

struct FakeOutput {
    HRESULT status;
    int releases = 0;
    HRESULT ReleaseFrame() { ++releases; return status; }
};

int main() {
    const HRESULT statuses[] = {S_OK, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_ACCESS_LOST, E_ACCESSDENIED};
    for (HRESULT status : statuses) {
        for (int result = 1; result <= 2; ++result) {
            FakeOutput output{status};
            auto frame = desktop_frame::consume(output, [&] {
                assert(output.releases == 0);
                return result; // Encoded frame or pointer-only update.
            });
            assert(output.releases == 1 && frame.result == result && frame.release == status);
        }
        FakeOutput output{status};
        try {
            desktop_frame::consume(output, []() -> int { throw 42; });
            return 1;
        } catch (int error) {
            assert(error == 42 && output.releases == 1);
        }
    }
}
