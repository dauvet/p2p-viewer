#define NOMINMAX
#include "hwenc.h"
#include "desktop_frame.h"
#include <d3d11.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include <core/Factory.h>
#include <components/VideoEncoderVCE.h>
#include <components/VideoEncoderHEVC.h>
#include <cstdio>
#include <memory>
#include <vector>

using Microsoft::WRL::ComPtr;
using namespace amf;
static thread_local char message[512];
extern "C" const char* hw_error() { return message; }

struct Failure { unsigned code; };
static void fail(const char* where, unsigned code) {
    snprintf(message, sizeof message, "%s (0x%08x)", where, code);
    throw Failure{code};
}
#define DX(call) do { HRESULT result_ = (call); if (FAILED(result_)) fail(#call, result_); } while(0)
#define AM(call) do { AMF_RESULT result_ = (call); if (result_ != AMF_OK) fail(#call, result_); } while(0)

struct HwEncContext {
    bool trackPointer{}, changed{};
    HwPointer pointer{};
    std::vector<uint8_t> bitmap;
    void updatePointer(const DXGI_OUTDUPL_FRAME_INFO& info) {
        changed = info.LastMouseUpdateTime.QuadPart || info.PointerShapeBufferSize;
        if (!changed) return;
        if (info.LastMouseUpdateTime.QuadPart) {
            pointer.visible = info.PointerPosition.Visible != FALSE;
            // DXGI reports the bitmap origin in output coordinates, not the hotspot.
            if (pointer.visible) {
                pointer.x = info.PointerPosition.Position.x;
                pointer.y = info.PointerPosition.Position.y;
            }
        }
        pointer.length = 0;
        pointer.type = 0;
        if (!info.PointerShapeBufferSize) return;
        pointer.type = UINT32_MAX; // Invalidate the cached shape on a failed read.
        if (info.PointerShapeBufferSize > 2 * 1024 * 1024) return;
        bitmap.resize(info.PointerShapeBufferSize);
        DXGI_OUTDUPL_POINTER_SHAPE_INFO shape{};
        UINT used = 0;
        HRESULT status = duplication->GetFramePointerShape(info.PointerShapeBufferSize,
            bitmap.data(), &used, &shape);
        if (FAILED(status) || !used || used > bitmap.size()) return;
        pointer.type = shape.Type;
        pointer.width = shape.Width;
        pointer.height = shape.Height;
        pointer.pitch = shape.Pitch;
        pointer.length = used;
        pointer.pixels = bitmap.data();
    }
    HMODULE runtime{};
    ComPtr<ID3D11Device> device;
    ComPtr<IDXGIOutputDuplication> duplication;
    AMFContextPtr context;
    AMFComponentPtr encoder;
    AMFBufferPtr output;
    RECT desktop{};
    LUID adapterId{};
    WCHAR displayName[32]{};
    uint32_t requestedFps{}, requestedAu{};
    bool hevc;
    int pattern;
    uint64_t acquired{}, timeouts{}, merged{}, pointerOnly{};
    LARGE_INTEGER frequency{};
    int64_t waitTicks{};
    ComPtr<ID3D11Texture2D> test;
    ComPtr<ID3D11RenderTargetView> view;
    ComPtr<ID3D11DeviceContext> immediate;
    uint32_t fps, rate, width, height;
    bool adaptiveGop = false;
    int64_t index = 0, lastIdr = 0;
    uint32_t gopSeconds = 1;

    ~HwEncContext() {
        if (acquired || timeouts) {
            printf("DXGI acquired %llu | pointer-only %llu | merged updates %llu | timeouts %llu | total wait %.3f s\n",
                acquired, pointerOnly, merged, timeouts, double(waitTicks) / frequency.QuadPart);
            fflush(stdout);
        }
        shutdown();
    }

    void shutdown() {
        duplication.Reset();
        output = nullptr;
        if (encoder) encoder->Terminate();
        encoder = nullptr;
        if (context) context->Terminate();
        context = nullptr;
        if (runtime) FreeLibrary(runtime);
        runtime = nullptr;
        view.Reset();
        immediate.Reset();
        test.Reset();
        device.Reset();
    }

    void bitrate(uint32_t mbps) {
        AM(encoder->SetProperty(hevc ? AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE :
            AMF_VIDEO_ENCODER_TARGET_BITRATE, amf_int64(mbps) * 1000000));
        rate = mbps;
    }

    void start(uint32_t mbps, uint32_t au_bytes, const HwEncContext* previous = nullptr) {
        requestedFps = fps;
        requestedAu = au_bytes;
        ComPtr<IDXGIFactory1> factory;
        DX(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
        ComPtr<IDXGIAdapter1> adapter;
        ComPtr<IDXGIOutput> display;
        DXGI_ADAPTER_DESC1 gpu{};
        for (UINT i = 0; !display; ++i) {
            HRESULT hr = factory->EnumAdapters1(i, adapter.ReleaseAndGetAddressOf());
            if (hr == DXGI_ERROR_NOT_FOUND) fail("No active AMD display for AMF", hr);
            DX(hr);
            DX(adapter->GetDesc1(&gpu));
            if (gpu.VendorId != 0x1002) continue;
            if (previous && (gpu.AdapterLuid.LowPart != previous->adapterId.LowPart ||
                             gpu.AdapterLuid.HighPart != previous->adapterId.HighPart)) continue;
            for (UINT j = 0;; ++j) {
                hr = adapter->EnumOutputs(j, display.ReleaseAndGetAddressOf());
                if (hr == DXGI_ERROR_NOT_FOUND) break;
                DX(hr);
                DXGI_OUTPUT_DESC desc{};
                DX(display->GetDesc(&desc));
                if (desc.AttachedToDesktop && (!previous || !wcscmp(previous->displayName, desc.DeviceName))) {
                    adapterId = gpu.AdapterLuid;
                    wcscpy_s(displayName, desc.DeviceName);
                    desktop = desc.DesktopCoordinates;
                    break;
                }
                display.Reset();
            }
        }
        DX(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, nullptr));
        ComPtr<IDXGIOutput1> monitor;
        DX(display.As(&monitor));
        DXGI_OUTDUPL_DESC desc{};
        if (pattern) {
            D3D11_TEXTURE2D_DESC d{};
            d.Width = pattern >= 2 ? 2560 : 1920;
            d.Height = pattern >= 2 ? 1440 : 1080;
            d.ArraySize = d.MipLevels = d.SampleDesc.Count = 1;
            d.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            d.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            DX(device->CreateTexture2D(&d, nullptr, &test));
            DX(device->CreateRenderTargetView(test.Get(), nullptr, &view));
            device->GetImmediateContext(&immediate);
            if (pattern == 3) {
                // Deterministic textured input for encoder tests only. Upload once.
                auto pixels = std::make_unique<uint32_t[]>(d.Width * d.Height);
                uint32_t seed = 42;
                for (UINT y = 0; y < d.Height; ++y) {
                    for (UINT x = 0; x < d.Width; ++x) {
                        seed = seed * 1664525u + 1013904223u;
                        const uint32_t v = 48 + ((x ^ y) & 127) + (seed >> 27);
                        pixels[y*d.Width+x] = 0xff000000u | (v * 0x010101u);
                    }
                }
                immediate->UpdateSubresource(test.Get(), 0, nullptr, pixels.get(), d.Width * 4, 0);
            }
            desc.ModeDesc.Width = d.Width;
            desc.ModeDesc.Height = d.Height;
            desc.Rotation = DXGI_MODE_ROTATION_IDENTITY;
        } else {
            DX(monitor->DuplicateOutput(device.Get(), &duplication));
            duplication->GetDesc(&desc);
            QueryPerformanceFrequency(&frequency);
            const auto hz = desc.ModeDesc.RefreshRate;
            if (hz.Denominator && hz.Numerator) {
                const double refresh = double(hz.Numerator) / hz.Denominator;
                const auto rounded = static_cast<uint32_t>(refresh + 0.5);
                if (rounded && rounded < fps) fps = rounded;
                printf("DXGI mode %.2f Hz | capped at %u FPS\n", refresh, fps);
            }
        }
        auto w = desc.ModeDesc.Width, h = desc.ModeDesc.Height;
        width = w;
        height = h;
        if (desc.Rotation != DXGI_MODE_ROTATION_IDENTITY || (w | h) & 1)
            fail("Expected unrotated display with even dimensions", desc.Rotation);
        runtime = LoadLibraryExW(AMF_DLL_NAME, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!runtime) fail("AMF runtime", GetLastError());
        auto init = reinterpret_cast<AMFInit_Fn>(GetProcAddress(runtime, AMF_INIT_FUNCTION_NAME));
        if (!init) fail("AMFInit", GetLastError());
        AMFFactory* api = nullptr;
        AM(init(AMF_FULL_VERSION, &api));
        AM(api->CreateContext(&context));
        AM(context->InitDX11(device.Get()));
        AM(api->CreateComponent(context, hevc ? AMFVideoEncoder_HEVC : AMFVideoEncoderVCE_AVC, &encoder));
        auto set = [&](const wchar_t* key, auto value) {
            auto rc = encoder->SetProperty(key, value);
            if (rc != AMF_OK) {
                snprintf(message, sizeof message, "AMF %ls failed (%d)", key, rc);
                throw Failure{};
            }
        };
        if (hevc) {
            set(AMF_VIDEO_ENCODER_HEVC_USAGE, AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY);
            set(AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD, AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR);
            set(AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, amf_int64(fps));
            set(AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT, amf_int64(((w+63)/64 * ((h+63)/64)+fps-1)/fps));
        } else {
            set(AMF_VIDEO_ENCODER_USAGE, AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY);
            set(AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD, AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR);
            set(AMF_VIDEO_ENCODER_B_PIC_PATTERN, amf_int64(0));
            set(AMF_VIDEO_ENCODER_IDR_PERIOD, amf_int64(fps) * (adaptiveGop ? 4 : 1));
            set(AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT, amf_int64(((w+15)/16 * ((h+15)/16)+fps-1)/fps));
        }
        set(hevc ? AMF_VIDEO_ENCODER_HEVC_FRAMESIZE : AMF_VIDEO_ENCODER_FRAMESIZE, AMFConstructSize(w,h));
        set(hevc ? AMF_VIDEO_ENCODER_HEVC_FRAMERATE : AMF_VIDEO_ENCODER_FRAMERATE, AMFConstructRate(fps,1));
        set(hevc ? AMF_VIDEO_ENCODER_HEVC_LOWLATENCY_MODE : AMF_VIDEO_ENCODER_LOWLATENCY_MODE, true);
        set(hevc ? AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT : AMF_VIDEO_ENCODER_QUERY_TIMEOUT, amf_int64(10));
        bitrate(mbps);
        // AMF expresses this rate-control hint in bits. Never truncate the bitstream.
        if (!hevc && au_bytes) {
            auto rc = encoder->SetProperty(AMF_VIDEO_ENCODER_MAX_AU_SIZE, amf_int64(au_bytes) * 8);
            if (rc != AMF_OK)
                fprintf(stderr, "AMF MaxAUSize rejected (%d), keeping driver defaults\n", int(rc));
            else
                printf("AMF AVC requested MaxAUSize %u bytes\n", au_bytes);
        }
        AM(encoder->Init(AMF_SURFACE_BGRA, w, h));
        printf("%ls | %s %ux%u | AMF %s %u FPS %u Mbps\n",gpu.Description,pattern?"GPU pattern":"DXGI",w,h,hevc?"HEVC":"AVC",fps,mbps);
        fflush(stdout);
    }

    LARGE_INTEGER started;
    int next(bool idr, uint32_t mbps, uint32_t wait_ms) {
        output = nullptr;
        if (rate != mbps) bitrate(mbps);
        if (pattern) return encode(idr, {});
        DXGI_OUTDUPL_FRAME_INFO info{};
        ComPtr<IDXGIResource> resource;
        LARGE_INTEGER before, after;
        QueryPerformanceCounter(&before);
        HRESULT status = duplication->AcquireNextFrame(wait_ms, &info, &resource);
        QueryPerformanceCounter(&after);
        waitTicks += after.QuadPart - before.QuadPart;
        if (status == DXGI_ERROR_WAIT_TIMEOUT) {
            ++timeouts;
            return 0;
        }
        if (FAILED(status)) return frameError("AcquireNextFrame", status);

        ++acquired;
        if (!info.LastPresentTime.QuadPart) ++pointerOnly;
        if (info.AccumulatedFrames > 1) merged += info.AccumulatedFrames - 1;
        // Release the AMF input and all texture references before ReleaseFrame.
        // A failed release invalidates this result, including pointer-only polls.
        auto frame = desktop_frame::consume(*duplication.Get(), [&] {
            if (trackPointer) updatePointer(info);
            const int result = info.LastPresentTime.QuadPart ? encode(idr, resource) : 2;
            resource.Reset();
            return result;
        });
        if (FAILED(frame.release)) return frameError("ReleaseFrame", frame.release);
        return frame.result;
    }

    int frameError(const char* operation, HRESULT hr) {
        const char* reason = desktop_frame::reopenReason(hr);
        if (!reason) fail(operation, hr);
        snprintf(message, sizeof message, "%s: %s (0x%08x), acquired=%llu, pointer-only=%llu",
            operation, reason, static_cast<unsigned>(hr), acquired, pointerOnly);
        duplication.Reset();
        return HW_REOPEN_REQUIRED;
    }

    int encode(bool idr, const ComPtr<IDXGIResource>& resource) {
        QueryPerformanceCounter(&started);
        ComPtr<ID3D11Texture2D> texture;
        if (pattern) {
            const float color[] = {float(index%60)/60,0.3f,0.5f,1};
            if (pattern != 3) immediate->ClearRenderTargetView(view.Get(), color);
            texture = test;
        } else {
            DX(resource.As(&texture));
        }
        AMFSurfacePtr input;
        AM(context->CreateSurfaceFromDX11Native(texture.Get(), &input, nullptr));
        input->SetPts(index * 10000000 / fps);
        input->SetDuration(10000000 / fps);
        // Lengthen stable AVC runs. A refresh request or sender drop always wins.
        if (adaptiveGop) {
            if (idr) gopSeconds = 1;
            else if (index - lastIdr >= gopSeconds * fps) {
                idr = true;
                if (gopSeconds < 4) gopSeconds *= 2;
            }
            if (idr) lastIdr = index;
        }
        if (idr || (!adaptiveGop && index % fps == 0)) {
            if (hevc) {
                AM(input->SetProperty(AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE, AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR));
                AM(input->SetProperty(AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, true));
            } else {
                AM(input->SetProperty(AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE, AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR));
                AM(input->SetProperty(AMF_VIDEO_ENCODER_INSERT_SPS, true));
                AM(input->SetProperty(AMF_VIDEO_ENCODER_INSERT_PPS, true));
            }
        }
        AM(encoder->SubmitInput(input));
        ++index;
        // Keep the acquired desktop texture leased until the encoder finishes.
        auto deadline = GetTickCount64() + 1500;
        do {
            AMFDataPtr data;
            auto rc = encoder->QueryOutput(&data);
            if (rc != AMF_REPEAT) AM(rc);
            if (data) {
                output = AMFBufferPtr(data);
                if (!output || !output->GetSize() || output->GetSize() > UINT32_MAX || !output->GetNative())
                    fail("Invalid bitstream", 0);
                return 1;
            }
        } while (GetTickCount64() < deadline);
        fail("AMF output timeout", 0);
        return -1;
    }
};

extern "C" HwEncContext* hw_open(uint32_t fps, uint32_t mbps, int hevc, int pattern, int adaptive_gop, uint32_t au_bytes) {
    try {
        if ((fps != 60 && fps != 120) || !mbps || mbps > 100) fail("Invalid settings",0);
        auto p = std::make_unique<HwEncContext>();
        p->adaptiveGop = adaptive_gop && !hevc;
        p->fps = fps;
        p->pattern = pattern; p->hevc = hevc != 0;
        p->start(mbps, au_bytes);
        return p.release();
    } catch (Failure&) {} catch (...) { strcpy_s(message,"AMF initialization failed"); }
    return nullptr;
}
extern "C" int hw_reopen(HwEncContext** ctx, uint32_t mbps) {
    auto* old = *ctx;
    old->shutdown(); // Keep identity and settings during retries, never two live AMF encoders.
    try {
        auto fresh = std::make_unique<HwEncContext>();
        fresh->fps = old->requestedFps;
        fresh->pattern = old->pattern;
        fresh->hevc = old->hevc;
        fresh->adaptiveGop = old->adaptiveGop;
        fresh->start(mbps, old->requestedAu, old);
        *ctx = fresh.release();
        delete old;
        return 1;
    } catch (const Failure& e) {
        // Access denied and unrelated device/encoder failures remain terminal.
        switch (e.code) {
            case DXGI_ERROR_ACCESS_LOST:
            case DXGI_ERROR_NOT_FOUND:
            case DXGI_ERROR_NOT_CURRENTLY_AVAILABLE:
            case DXGI_ERROR_UNSUPPORTED:
            case DXGI_ERROR_MODE_CHANGE_IN_PROGRESS:
                return 0;
        }
    } catch (...) { strcpy_s(message,"Capture reopen failed"); }
    return -1;
}
extern "C" int hw_next(HwEncContext* p, int idr, uint32_t mbps, uint32_t wait_ms, const uint8_t** data, uint32_t* len, uint32_t* encode_us) {
    try {
        const int status = p->next(idr != 0, mbps, wait_ms);
        if (status != 1) return status;
        LARGE_INTEGER now, freq;
        QueryPerformanceCounter(&now);
        QueryPerformanceFrequency(&freq);
        *encode_us = uint32_t((now.QuadPart - p->started.QuadPart)*1000000/freq.QuadPart);
        *data = static_cast<const uint8_t*>(p->output->GetNative());
        *len = static_cast<uint32_t>(p->output->GetSize());
        return 1;
    } catch (Failure&) {} catch (...) { strcpy_s(message,"AMF capture failed"); }
    return -1;
}
extern "C" void hw_track_pointer(HwEncContext* p) { p->trackPointer = true; }
extern "C" int hw_pointer(const HwEncContext* p, HwPointer* out) {
    if (!p->changed) return 0;
    *out = p->pointer;
    return 1;
}
extern "C" void hw_close(HwEncContext* p) { delete p; }

extern "C" HwStats hw_stats(const HwEncContext* p) {
    return {p->width, p->height, p->fps, uint32_t(p->pointerOnly),
            uint32_t(p->merged), uint32_t(p->timeouts), p->desktop.left, p->desktop.top,
            p->desktop.right, p->desktop.bottom};
}
