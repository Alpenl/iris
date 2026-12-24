// No Iris or FFmpeg imports. Exercise the same stream both directly and via the Shell.
#define NOMINMAX
#include <windows.h>
#include <shlobj.h>
#include <shlwapi.h>
#include <thumbcache.h>
#include <wrl/client.h>
#include <cstdio>
#include <chrono>
#include <vector>
#include <thumbnail_config.hpp>

using Microsoft::WRL::ComPtr;
class __declspec(uuid(IRIS_THUMBNAIL_CLSID)) Thumbnail;
#define CHECK(expr) do { HRESULT r = (expr); if (FAILED(r)) { \
    fprintf(stderr, "%s failed (%08lX)\n", #expr, r); return r; } } while (0)

static HRESULT direct(PCWSTR path, UINT size, HBITMAP* result) {
    HMODULE library = LoadLibraryExW(L"IrisThumbnail.dll", nullptr,
                                      LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!library) return HRESULT_FROM_WIN32(GetLastError());
    // One direct call per process. WRL releases its objects before the process exits.
    FARPROC address = GetProcAddress(library, "DllGetClassObject");
    if (!address) return E_NOINTERFACE;
    decltype(&DllGetClassObject) factory;
    memcpy(&factory, &address, sizeof(factory));
    ComPtr<IClassFactory> cls;
    CHECK(factory(__uuidof(Thumbnail), IID_PPV_ARGS(&cls)));
    ComPtr<IInitializeWithStream> init;
    CHECK(cls->CreateInstance(nullptr, IID_PPV_ARGS(&init)));
    ComPtr<IStream> stream;
    CHECK(SHCreateStreamOnFileEx(path, STGM_READ | STGM_SHARE_DENY_NONE, 0, FALSE, nullptr, &stream));
    CHECK(init->Initialize(stream.Get(), STGM_READ));
    ComPtr<IThumbnailProvider> provider;
    CHECK(init.As(&provider));
    WTS_ALPHATYPE type = WTSAT_UNKNOWN;
    CHECK(provider->GetThumbnail(size, result, &type));
    return type == WTSAT_RGB ? S_OK : E_UNEXPECTED;
}

static HRESULT shell(PCWSTR path, UINT size, bool cache, HBITMAP* result) {
    ComPtr<IShellItem> item;
    CHECK(SHCreateItemFromParsingName(path, nullptr, IID_PPV_ARGS(&item)));
    ComPtr<IThumbnailCache> thumbnails;
    CHECK(CoCreateInstance(CLSID_LocalThumbnailCache, nullptr, CLSCTX_INPROC_SERVER,
                           IID_PPV_ARGS(&thumbnails)));
    ComPtr<ISharedBitmap> image;
    WTS_CACHEFLAGS status{};
    auto flags = cache ? WTS_INCACHEONLY :
        static_cast<WTS_FLAGS>(WTS_FORCEEXTRACTION | WTS_REQUIRESURROGATE);
    CHECK(thumbnails->GetThumbnail(item.Get(), size, flags, &image, &status, nullptr));
    if (GetModuleHandleW(L"IrisThumbnail.dll")) return E_UNEXPECTED;
    if (cache && !(status & WTS_CACHED)) return E_UNEXPECTED;
    return image->Detach(result);
}

static HRESULT inspect(HBITMAP image) {
    BITMAP bm{};
    if (!image || !GetObjectW(image, sizeof(bm), &bm) || bm.bmBitsPixel != 32 ||
        bm.bmWidth <= 0 || bm.bmWidth > 1024 || bm.bmHeight <= 0 || bm.bmHeight > 1024)
        return E_UNEXPECTED;
    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = bm.bmWidth;
    info.bmiHeader.biHeight = -bm.bmHeight;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    std::vector<DWORD> pixels(bm.bmWidth * bm.bmHeight);
    HDC dc = CreateCompatibleDC(nullptr);
    if (!dc) return E_FAIL;
    int rows = GetDIBits(dc, image, 0, bm.bmHeight, pixels.data(), &info, DIB_RGB_COLORS);
    DeleteDC(dc);
    if (rows != bm.bmHeight) return E_FAIL;
    printf("\"width\":%ld,\"height\":%ld,", bm.bmWidth, bm.bmHeight);
    for (int i : {1, 3}) {
        DWORD rgb = pixels[(bm.bmHeight * i / 4) * bm.bmWidth + bm.bmWidth / 2];
        printf("\"%s\":[%lu,%lu,%lu],", i == 1 ? "top" : "bottom",
               (rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255);
    }
    return S_OK;
}

int wmain(int argc, wchar_t** argv) {
    if (argc != 4) return 2;
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) return 3;
    UINT size = _wtoi(argv[3]);
    HBITMAP image = nullptr;
    auto start = std::chrono::steady_clock::now();
    HRESULT hr = !wcscmp(argv[1], L"direct") ? direct(argv[2], size, &image) :
                 shell(argv[2], size, !wcscmp(argv[1], L"cache"), &image);
    double elapsed = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - start).count();
    printf("{");
    if (SUCCEEDED(hr)) hr = inspect(image);
    if (image) DeleteObject(image);
    printf("\"hr\":\"0x%08lX\",\"ms\":%.3f}\n", hr, elapsed);
    CoUninitialize();
    return FAILED(hr) ? 1 : 0;
}
