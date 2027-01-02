// Per-user Explorer integration. The same program handles Settings, in-place upgrades and Inno uninstall.
#define NOMINMAX
#include <windows.h>
#include <ktmw32.h>
#include <shlobj.h>
#include <filesystem>
#include <fstream>
#include <optional>
#include <vector>
#include "registration.hpp"

namespace fs = std::filesystem;
using namespace iris;
using std::wstring;
namespace {
constexpr wchar_t handler[] = L"\\ShellEx\\{E357FCCD-A995-4576-B01F-234630154E96}";
constexpr wchar_t systemVideo[] = L"{9DBD2C50-62AD-11D0-B806-00C04FD706EC}";

bool same(const wstring& a, const wstring& b) {
    return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_EQUAL;
}

bool validProvider(const wstring& value) {
    GUID guid{};
    return value.size() == 38 && value.front() == L'{' && value.back() == L'}' &&
           SUCCEEDED(CLSIDFromString(value.c_str(), &guid)) && !same(value, id);
}

void checked(LSTATUS status) {
    if (status != ERROR_SUCCESS) throw status;
}

struct Transaction {
    HANDLE tx = CreateTransaction(nullptr, nullptr, 0, 0, 0, 0, nullptr);
    Transaction() { if (tx == INVALID_HANDLE_VALUE) throw GetLastError(); }
    ~Transaction() { CloseHandle(tx); } // uncommitted changes roll back
    void commit() { if (!CommitTransaction(tx)) throw GetLastError(); }
};

struct Key {
    HKEY key = nullptr;
    Key(HANDLE tx, const wstring& path, bool create = false, HKEY base = HKEY_CURRENT_USER) {
        if (create) {
            checked(RegCreateKeyTransactedW(base, path.c_str(), 0, nullptr, 0, KEY_READ | KEY_WRITE,
                                             nullptr, &key, nullptr, tx, nullptr));
        } else {
            auto s = RegOpenKeyTransactedW(base, path.c_str(), 0, KEY_READ, &key, tx, nullptr);
            if (s != ERROR_FILE_NOT_FOUND && s != ERROR_PATH_NOT_FOUND) checked(s);
        }
    }
    ~Key() { if (key) RegCloseKey(key); }
    Key(const Key&) = delete;

    std::optional<wstring> value(PCWSTR name = nullptr) const {
        if (!key) return {};
        wchar_t data[32768];
        DWORD type = 0, len = sizeof(data);
        auto s = RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<BYTE*>(data), &len);
        if (s == ERROR_FILE_NOT_FOUND) return {};
        // A non-string or malformed binding is occupied, never a reason to
        // overwrite it or to strand our registrations on unrelated formats.
        if (s == ERROR_MORE_DATA) return wstring();
        checked(s);
        if (type != REG_SZ || !len || len % sizeof(wchar_t) || data[len / sizeof(wchar_t) - 1] ||
            (wcslen(data) + 1) * sizeof(wchar_t) != len) return wstring();
        return wstring(data);
    }

    void set(PCWSTR name, const wstring& data) {
        checked(RegSetValueExW(key, name, 0, REG_SZ, reinterpret_cast<const BYTE*>(data.c_str()),
                              static_cast<DWORD>((data.size() + 1) * sizeof(wchar_t))));
    }
};

void removeValues(HANDLE tx, const wstring& path, std::initializer_list<PCWSTR> names) {
    {
        HKEY raw = nullptr;
        auto openStatus =
            RegOpenKeyTransactedW(HKEY_CURRENT_USER, path.c_str(), 0, KEY_READ | KEY_WRITE, &raw, tx, nullptr);
        if (openStatus == ERROR_FILE_NOT_FOUND || openStatus == ERROR_PATH_NOT_FOUND) return;
        checked(openStatus);
        struct Guard {
            HKEY key;
            ~Guard() { RegCloseKey(key); }
        } guard{raw};
        for (auto name : names) {
            auto delStatus = RegDeleteValueW(raw, name);
            if (delStatus != ERROR_FILE_NOT_FOUND) checked(delStatus);
        }
        DWORD children = 0, values = 0;
        checked(RegQueryInfoKeyW(raw, nullptr, nullptr, nullptr, &children, nullptr, nullptr,
                                 &values, nullptr, nullptr, nullptr, nullptr));
        if (children || values) return;
    }
    auto keyStatus = RegDeleteKeyTransactedW(HKEY_CURRENT_USER, path.c_str(), 0, 0, tx, nullptr);
    if (keyStatus != ERROR_FILE_NOT_FOUND && keyStatus != ERROR_PATH_NOT_FOUND) checked(keyStatus);
}

// Normal enable never shadows third-party handlers. An explicit preference
// only changes the current user's extension binding, never ProgIDs or HKLM.
bool available(HANDLE tx, const wstring& ext) {
    std::vector<wstring> paths{ext, L"SystemFileAssociations\\" + ext, L"SystemFileAssociations\\video"};
    auto addProgId = [&](const std::optional<wstring>& progId) {
        if (progId && !progId->empty() && progId->find(L'\\') == wstring::npos)
            paths.push_back(*progId);
    };
    addProgId(Key(tx, L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\" +
                  ext + L"\\UserChoice").value(L"ProgId"));
    for (auto base : {HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE})
        addProgId(Key(tx, classes + ext, false, base).value());
    for (auto base : {HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE}) {
        for (const auto& path : paths) {
            if (base == HKEY_CURRENT_USER && path == ext) continue;
            auto value = Key(tx, classes + path + handler, false, base).value();
            if (value && !same(*value, systemVideo)) return false;
        }
    }
    return true;
}

fs::path cache() {
    PWSTR raw = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_LocalAppData, 0, nullptr, &raw))) throw E_FAIL;
    fs::path root(raw);
    CoTaskMemFree(raw);
    for (auto part : {L"Iris", L"ExplorerThumbnails", id}) {
        root /= part;
        auto attrs = GetFileAttributesW(root.c_str());
        if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT)) throw E_FAIL;
    }
    return root;
}

bool ownedCopy(const fs::path& path) {
    if (path.parent_path() != cache() || path.extension() != L".dll") return false;
    auto stem = path.stem().wstring();
    GUID guid;
    return stem.size() == 38 && stem.front() == L'{' && SUCCEEDED(CLSIDFromString(stem.c_str(), &guid));
}

fs::path copyDll(const fs::path& source) {
    GUID guid{};
    wchar_t name[40];
    if (FAILED(CoCreateGuid(&guid)) || !StringFromGUID2(guid, name, 40)) throw E_FAIL;
    auto path = cache() / (wstring(name) + L".dll");
    fs::create_directories(path.parent_path());
    fs::copy_file(source, path);
    return path;
}

bool identical(const fs::path& a, const fs::path& b) {
    if (!fs::exists(b) || fs::file_size(a) != fs::file_size(b)) return false;
    std::ifstream first(a, std::ios::binary), second(b, std::ios::binary);
    if (!first || !second) return false;
    char x[8192], y[8192];
    do {
        first.read(x, sizeof(x));
        second.read(y, sizeof(y));
        if (first.gcount() != second.gcount() || memcmp(x, y, size_t(first.gcount()))) return false;
    } while (first.good() && second.good());
    return first.eof() && second.eof();
}

// dllhost can keep an old COM library mapped after revocation. Only disposable
// copies live here, never the installed binaries or another application's files.
void collect(const fs::path& keep) noexcept try {
    std::error_code ec;
    auto root = cache();
    for (const auto& file : fs::directory_iterator(root, ec)) {
        if (file.path() != keep && ownedCopy(file.path()) && file.is_regular_file(ec))
            fs::remove(file.path(), ec);
    }
    if (keep.empty()) fs::remove(root, ec);
} catch (...) {
    // Cleanup is best-effort after commit. A later sync retries locked copies.
}

const char* run(const wstring& action, const fs::path& root) {
    Transaction tx;
    auto base = root.wstring();
    auto prior = Key(tx.tx, serverKey).value();
    if (prior) {
        auto who = Key(tx.tx, serverKey).value(owner);
        if (!who || !same(*who, base) || !ownedCopy(*prior)) return "other";
    } else if (Key(tx.tx, classKey).key) {
        return "other";
    }
    if (!prior) {
        if (action == L"sync" || action == L"disable") {
            collect({});
            return "off";
        }
        // Portable builds and delta updates from older installers have no
        // uninstall hook. Never register a persistent override in that case.
        auto installed = Key(tx.tx, installKey).value(L"ThumbnailUninstaller");
        if (!installed || !same(*installed, base)) return "setup";
    }

    bool changed = false;
    std::vector<wstring> ours, free;
    // Each explicit override records the previous per-user CLSID on our
    // server key, in the same transaction. "-" means inherit from the system.
    for (const auto ext : extensions) {
        wstring path = wstring(classes) + ext + handler;
        Key binding(tx.tx, path);
        auto value = binding.value();
        auto previous = Key(tx.tx, serverKey).value(ext);
        bool owned = value && same(*value, id);
        if (previous && !owned && action != L"status") {
            // A later user choice supersedes both Iris and the saved binding.
            removeValues(tx.tx, serverKey, {ext});
        }
        if (owned) {
            if (!prior) throw ERROR_INVALID_DATA;
            if (action == L"disable" || (action == L"sync" && !previous && !available(tx.tx, ext))) {
                if (previous && *previous != L"-") {
                    if (!validProvider(*previous)) throw ERROR_INVALID_DATA;
                    Key(tx.tx, path, true).set(nullptr, *previous);
                } else {
                    removeValues(tx.tx, path, {nullptr});
                    removeValues(tx.tx, wstring(classes) + ext + L"\\ShellEx", {});
                }
                if (previous) removeValues(tx.tx, serverKey, {ext});
                changed = true;
            } else {
                if (action == L"prefer" && !previous) Key(tx.tx, serverKey, true).set(ext, L"-");
                ours.push_back(path);
            }
        } else if (action == L"prefer" && (!value || validProvider(*value))) {
            Key(tx.tx, serverKey, true).set(ext, value.value_or(L"-"));
            Key(tx.tx, path, true).set(nullptr, id);
            ours.push_back(path);
            changed = true;
        } else if (!binding.key && (action == L"status" || action == L"enable") && available(tx.tx, ext)) {
            free.push_back(path);
        }
    }
    if (action == L"status") {
        if (!prior) return free.empty() ? "blocked" : "off";
        if (ours.empty()) return "displaced";
        if (!fs::is_regular_file(*prior)) return "broken";
        return ours.size() == std::size(extensions) ? "on" : "partial";
    }

    if (action == L"prefer" && ours.empty() && !prior) return "blocked";

    // Stage before publishing. A failed copy, registry operation, or transaction
    // commit leaves the old server and every extension binding intact.
    fs::path active;
    fs::path staged;
    try {
        if (action == L"enable") {
            if (ours.empty() && free.empty()) {
                if (!prior) return "blocked";
            } else if (!free.empty()) {
                for (auto& key : free) Key(tx.tx, key, true).set(nullptr, id);
                ours.insert(ours.end(), free.begin(), free.end());
                changed = true;
            }
        }
        if (ours.empty()) {
            if (prior) {
                removeValues(tx.tx, serverKey, {nullptr, owner, L"ThreadingModel"});
                removeValues(tx.tx, classKey, {});
                changed = true;
            }
        } else {
            auto dll = root / L"IrisThumbnail.dll";
            if (prior && identical(dll, *prior)) active = *prior;
            else {
                active = staged = copyDll(dll);
                Key server(tx.tx, serverKey, true);
                server.set(nullptr, active.wstring());
                server.set(owner, base);
                server.set(L"ThreadingModel", L"Apartment");
                changed = true;
            }
        }
        tx.commit();
    } catch (...) {
        std::error_code ec;
        if (!staged.empty()) fs::remove(staged, ec);
        throw;
    }
    if (changed || action != L"sync")
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, nullptr, nullptr);
    collect(active);
    if (ours.empty()) return "off";
    return ours.size() == std::size(extensions) ? "on" : "partial";
}
} // namespace

int wmain(int argc, wchar_t** argv) {
    if (argc != 2) return 2;
    wstring action(argv[1]);
    if (action != L"enable" && action != L"prefer" && action != L"disable" &&
        action != L"status" && action != L"sync") return 2;
    // Serialize UI, automatic refresh and uninstaller for this user's session.
    // Scope to `Local\` so other users on the same host never collide on DACLs.
    HANDLE guard = CreateMutexW(nullptr, FALSE, L"Local\\Iris.ExplorerThumbnails." IRIS_WIDE(IRIS_THUMBNAIL_CLSID));
    if (!guard) return 1;
    auto wait = WaitForSingleObject(guard, 5000);
    if (wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED) {
        CloseHandle(guard);
        return 1;
    }
    int result = 1;
    try {
        wchar_t exe[32768];
        auto n = GetModuleFileNameW(nullptr, exe, _countof(exe));
        if (!n || n >= _countof(exe)) throw E_FAIL;
        auto root = fs::path(exe).parent_path();
        if (root.wstring().substr(1, 2) != L":\\") throw E_FAIL;
        puts(run(action, root));
        result = 0;
    } catch (...) {}
    ReleaseMutex(guard);
    CloseHandle(guard);
    return result;
}
