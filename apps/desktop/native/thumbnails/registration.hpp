#pragma once
#include <windows.h>
#include <string>

#include <thumbnail_config.hpp>

namespace iris {
#define IRIS_WIDE_IMPL(x) L##x
#define IRIS_WIDE(x) IRIS_WIDE_IMPL(x)
inline constexpr wchar_t id[] = L"{" IRIS_WIDE(IRIS_THUMBNAIL_CLSID) L"}";
inline constexpr wchar_t classes[] = L"Software\\Classes\\";
inline const std::wstring classKey = std::wstring(classes) + L"CLSID\\" + id;
inline const std::wstring serverKey = classKey + L"\\InprocServer32";
inline constexpr wchar_t owner[] = L"IrisRoot";
inline std::wstring mediaRoot() {
    std::wstring path(32768, L'\0');
    DWORD bytes = static_cast<DWORD>(path.size() * sizeof(wchar_t));
    LSTATUS status = RegGetValueW(HKEY_CURRENT_USER, serverKey.c_str(), owner, RRF_RT_REG_SZ,
                                   nullptr, path.data(), &bytes);
    if (status != ERROR_SUCCESS || bytes <= sizeof(wchar_t)) throw E_FAIL;
    path.resize(bytes / sizeof(wchar_t) - 1);
    if (path.size() < 3 || path[1] != L':' || path[2] != L'\\' || path.find(L'\0') != path.npos)
        throw E_FAIL;
    return path;
}
} // namespace iris
