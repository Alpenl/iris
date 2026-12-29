// A Shell COM surrogate starts in System32. Resolve only the owning Iris installation's
// runtime, without changing PATH or the host process DLL search policy.
#define NOMINMAX
#include <windows.h>
#include <propsys.h>
#include <thumbcache.h>
#include <wrl.h>
#include <wrl/module.h>
#include <string>
#include "registration.hpp"

namespace iris {
struct Source {
    IStream* stream;
    int read(uint8_t* data, int count) {
        ULONG got = 0;
        return FAILED(stream->Read(data, count, &got)) ? -1 : static_cast<int>(got);
    }
    int64_t size() {
        STATSTG stat{};
        return FAILED(stream->Stat(&stat, STATFLAG_NONAME)) ? -1 : int64_t(stat.cbSize.QuadPart);
    }
    int64_t seek(int64_t offset, int origin) {
        LARGE_INTEGER distance{};
        distance.QuadPart = offset;
        ULARGE_INTEGER position{};
        return FAILED(stream->Seek(distance, origin, &position)) ? -1 : int64_t(position.QuadPart);
    }
};

struct Library {
    HMODULE handle;
    Library(const char* name, int major) {
        auto path = mediaRoot() + L"\\" + std::wstring(name, name + strlen(name))
                    + L"-" + std::to_wstring(major) + L".dll";
        handle = LoadLibraryExW(path.c_str(), nullptr,
                 LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!handle) throw HRESULT_FROM_WIN32(GetLastError());
    }
    ~Library() { FreeLibrary(handle); }
    Library(const Library&) = delete;

    template<class Fn> Fn resolve(const char* name) const {
        FARPROC address = GetProcAddress(handle, name);
        if (!address) throw HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
        Fn fn;
        static_assert(sizeof(fn) == sizeof(address));
        memcpy(&fn, &address, sizeof(fn));
        return fn;
    }
};

} // namespace iris
#include "decode.hpp"

using namespace Microsoft::WRL;
class __declspec(uuid(IRIS_THUMBNAIL_CLSID)) Thumbnail final
    : public RuntimeClass<RuntimeClassFlags<ClassicCom>, IInitializeWithStream, IThumbnailProvider> {
    ComPtr<IStream> source;
public:
    HRESULT STDMETHODCALLTYPE Initialize(IStream* input, DWORD) override {
        if (!input) return E_INVALIDARG;
        if (source) return HRESULT_FROM_WIN32(ERROR_ALREADY_INITIALIZED);
        source = input;
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE GetThumbnail(UINT cx, HBITMAP* result, WTS_ALPHATYPE* alpha) override {
        if (!result || !alpha) return E_POINTER;
        *result = nullptr;
        *alpha = WTSAT_UNKNOWN;
        if (!source || !cx) return E_INVALIDARG;
        try {
            iris::Input input{{source.Get()}};
            iris::Image image;
            int limit = static_cast<int>(std::min<UINT>(cx, static_cast<UINT>(iris::kMaxThumbnailSize)));
            if (!iris::Decode{}.extract(input, limit, image)) return E_FAIL;
            BITMAPINFO info{};
            info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
            info.bmiHeader.biWidth = image.width;
            info.bmiHeader.biHeight = -image.height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            void* pixels = nullptr;
            *result = CreateDIBSection(nullptr, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
            if (!*result) return E_OUTOFMEMORY;
            memcpy(pixels, image.bgra.data(), image.bgra.size() * sizeof(uint32_t));
            *alpha = WTSAT_RGB;
            return S_OK;
        } catch (HRESULT hr) {
            return hr;
        } catch (...) {
            return E_OUTOFMEMORY;
        }
    }
};

CoCreatableClass(Thumbnail);

STDAPI DllGetClassObject(REFCLSID id, REFIID iid, void** out) {
    return Module<InProc>::GetModule().GetClassObject(id, iid, out);
}

STDAPI DllCanUnloadNow() {
    return Module<InProc>::GetModule().GetObjectCount() == 0 ? S_OK : S_FALSE;
}
