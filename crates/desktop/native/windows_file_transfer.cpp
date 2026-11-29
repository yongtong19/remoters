#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX

#include <windows.h>
#include <exdisp.h>
#include <knownfolders.h>
#include <objbase.h>
#include <ole2.h>
#include <oleauto.h>
#include <oleidl.h>
#include <servprov.h>
#include <shellapi.h>
#include <shldisp.h>
#include <shlguid.h>
#include <shlobj.h>

#include <atomic>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

namespace {

enum : uint8_t {
    kWinDropFailed = 0,
    kWinDropDesktop = 1,
    kWinDropExplorer = 2,
    kWinDropOleAccepted = 3,
    kWinDropOleRejected = 4,
};

std::wstring utf8_to_wide(const char *s) {
    if (!s || *s == '\0') {
        return L"";
    }
    int len = MultiByteToWideChar(CP_UTF8, 0, s, -1, nullptr, 0);
    if (len <= 0) {
        return L"";
    }
    std::wstring out(static_cast<size_t>(len), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, s, -1, &out[0], len);
    if (!out.empty() && out.back() == L'\0') {
        out.pop_back();
    }
    return out;
}

std::string wide_to_utf8(const wchar_t *ws) {
    if (!ws || *ws == L'\0') {
        return "";
    }
    int len = WideCharToMultiByte(CP_UTF8, 0, ws, -1, nullptr, 0, nullptr, nullptr);
    if (len <= 0) {
        return "";
    }
    std::string out(static_cast<size_t>(len), '\0');
    WideCharToMultiByte(CP_UTF8, 0, ws, -1, &out[0], len, nullptr, nullptr);
    if (!out.empty() && out.back() == '\0') {
        out.pop_back();
    }
    return out;
}

bool open_clipboard_with_retry() {
    for (int attempt = 0; attempt < 8; ++attempt) {
        if (OpenClipboard(nullptr)) {
            return true;
        }
        Sleep(5);
    }
    return false;
}

HGLOBAL build_hdrop_global(const std::vector<std::wstring> &paths) {
    if (paths.empty()) {
        return nullptr;
    }
    size_t chars = 1; // trailing extra NUL terminator
    for (const auto &path : paths) {
        chars += path.size() + 1;
    }
    size_t bytes = sizeof(DROPFILES) + chars * sizeof(wchar_t);
    HGLOBAL hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
    if (!hmem) {
        return nullptr;
    }
    auto *raw = static_cast<uint8_t *>(GlobalLock(hmem));
    if (!raw) {
        GlobalFree(hmem);
        return nullptr;
    }
    auto *df = reinterpret_cast<DROPFILES *>(raw);
    df->pFiles = sizeof(DROPFILES);
    df->pt.x = 0;
    df->pt.y = 0;
    df->fNC = FALSE;
    df->fWide = TRUE;
    auto *dst = reinterpret_cast<wchar_t *>(raw + sizeof(DROPFILES));
    for (const auto &path : paths) {
        std::memcpy(dst, path.c_str(), (path.size() + 1) * sizeof(wchar_t));
        dst += path.size() + 1;
    }
    *dst = L'\0';
    GlobalUnlock(hmem);
    return hmem;
}

bool is_existing_directory(const std::wstring &path) {
    if (path.empty()) {
        return false;
    }
    DWORD attrs = GetFileAttributesW(path.c_str());
    return attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
}

std::wstring window_class_name(HWND hwnd) {
    if (!hwnd) {
        return L"";
    }
    wchar_t buf[128]{};
    int len = GetClassNameW(hwnd, buf, static_cast<int>(sizeof(buf) / sizeof(buf[0])));
    if (len <= 0) {
        return L"";
    }
    return std::wstring(buf, static_cast<size_t>(len));
}

bool query_desktop_folder(std::wstring &out_path) {
    PWSTR raw = nullptr;
    HRESULT hr = SHGetKnownFolderPath(FOLDERID_Desktop, 0, nullptr, &raw);
    if (FAILED(hr) || !raw) {
        return false;
    }
    std::wstring path(raw);
    CoTaskMemFree(raw);
    if (!is_existing_directory(path)) {
        return false;
    }
    out_path = std::move(path);
    return true;
}

bool query_explorer_folder_sta(HWND target_root, std::wstring &out_path) {
    if (!target_root) {
        return false;
    }
    IShellWindows *shell_windows = nullptr;
    HRESULT hr = CoCreateInstance(
        CLSID_ShellWindows,
        nullptr,
        CLSCTX_ALL,
        IID_IShellWindows,
        reinterpret_cast<void **>(&shell_windows)
    );
    if (FAILED(hr) || !shell_windows) {
        return false;
    }

    long count = 0;
    std::wstring fallback_path;
    bool found_visible = false;
    if (SUCCEEDED(shell_windows->get_Count(&count)) && count > 0) {
        for (long i = 0; i < count; ++i) {
            VARIANT index;
            VariantInit(&index);
            index.vt = VT_I4;
            index.lVal = i;
            IDispatch *disp = nullptr;
            hr = shell_windows->Item(index, &disp);
            VariantClear(&index);
            if (FAILED(hr) || !disp) {
                continue;
            }

            IWebBrowserApp *browser = nullptr;
            hr = disp->QueryInterface(IID_IWebBrowserApp, reinterpret_cast<void **>(&browser));
            if (SUCCEEDED(hr) && browser) {
                SHANDLE_PTR raw_hwnd = 0;
                if (SUCCEEDED(browser->get_HWND(&raw_hwnd)) &&
                    reinterpret_cast<HWND>(raw_hwnd) == target_root) {
                    IServiceProvider *sp = nullptr;
                    if (SUCCEEDED(browser->QueryInterface(IID_IServiceProvider, reinterpret_cast<void **>(&sp))) && sp) {
                        IShellBrowser *sb = nullptr;
                        if (SUCCEEDED(sp->QueryService(SID_STopLevelBrowser, IID_IShellBrowser, reinterpret_cast<void **>(&sb))) && sb) {
                            HWND tab_hwnd = nullptr;
                            bool tab_visible = SUCCEEDED(sb->GetWindow(&tab_hwnd)) && tab_hwnd && IsWindowVisible(tab_hwnd);
                            IShellView *sv = nullptr;
                            if (SUCCEEDED(sb->QueryActiveShellView(&sv)) && sv) {
                                IFolderView *fv = nullptr;
                                if (SUCCEEDED(sv->QueryInterface(IID_IFolderView, reinterpret_cast<void **>(&fv))) && fv) {
                                    IPersistFolder2 *pf = nullptr;
                                    if (SUCCEEDED(fv->GetFolder(IID_IPersistFolder2, reinterpret_cast<void **>(&pf))) && pf) {
                                        PIDLIST_ABSOLUTE pidl = nullptr;
                                        if (SUCCEEDED(pf->GetCurFolder(&pidl)) && pidl) {
                                            wchar_t buf[MAX_PATH * 4]{};
                                            if (SHGetPathFromIDListW(pidl, buf)) {
                                                std::wstring candidate(buf);
                                                if (is_existing_directory(candidate)) {
                                                    if (tab_visible) {
                                                        out_path = std::move(candidate);
                                                        found_visible = true;
                                                    } else if (fallback_path.empty()) {
                                                        fallback_path = std::move(candidate);
                                                    }
                                                }
                                            }
                                            CoTaskMemFree(pidl);
                                        }
                                        pf->Release();
                                    }
                                    fv->Release();
                                }
                                sv->Release();
                            }
                            sb->Release();
                        }
                        sp->Release();
                    }
                }
                browser->Release();
            }
            disp->Release();
            if (found_visible) {
                break;
            }
        }
    }
    shell_windows->Release();

    if (found_visible) {
        return true;
    }
    if (!fallback_path.empty()) {
        out_path = std::move(fallback_path);
        return true;
    }
    return false;
}

class HDropDataObject final : public IDataObject {
  public:
    explicit HDropDataObject(std::vector<std::wstring> paths) : paths_(std::move(paths)) {}

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) {
            return E_POINTER;
        }
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IDataObject)) {
            *ppv = static_cast<IDataObject *>(this);
            AddRef();
            return S_OK;
        }
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(ref_count_.fetch_add(1, std::memory_order_relaxed) + 1);
    }

    ULONG STDMETHODCALLTYPE Release() override {
        ULONG next = static_cast<ULONG>(ref_count_.fetch_sub(1, std::memory_order_acq_rel) - 1);
        if (next == 0) {
            delete this;
        }
        return next;
    }

    HRESULT STDMETHODCALLTYPE GetData(FORMATETC *fmt, STGMEDIUM *medium) override {
        if (!fmt || !medium) {
            return E_INVALIDARG;
        }
        if (QueryGetData(fmt) != S_OK) {
            return DV_E_FORMATETC;
        }
        HGLOBAL hmem = build_hdrop_global(paths_);
        if (!hmem) {
            return E_OUTOFMEMORY;
        }
        medium->tymed = TYMED_HGLOBAL;
        medium->hGlobal = hmem;
        medium->pUnkForRelease = nullptr;
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE GetDataHere(FORMATETC *, STGMEDIUM *) override {
        return DATA_E_FORMATETC;
    }

    HRESULT STDMETHODCALLTYPE QueryGetData(FORMATETC *fmt) override {
        if (!fmt) {
            return E_INVALIDARG;
        }
        if (fmt->cfFormat == CF_HDROP &&
            (fmt->dwAspect & DVASPECT_CONTENT) != 0 &&
            (fmt->tymed & TYMED_HGLOBAL) != 0 &&
            fmt->lindex == -1) {
            return S_OK;
        }
        return DV_E_FORMATETC;
    }

    HRESULT STDMETHODCALLTYPE GetCanonicalFormatEtc(FORMATETC *, FORMATETC *out) override {
        if (out) {
            out->ptd = nullptr;
        }
        return DATA_S_SAMEFORMATETC;
    }

    HRESULT STDMETHODCALLTYPE SetData(FORMATETC *, STGMEDIUM *, BOOL) override {
        return E_NOTIMPL;
    }

    HRESULT STDMETHODCALLTYPE EnumFormatEtc(DWORD direction, IEnumFORMATETC **pp_enum) override {
        if (!pp_enum) {
            return E_POINTER;
        }
        *pp_enum = nullptr;
        if (direction != DATADIR_GET) {
            return E_NOTIMPL;
        }
        FORMATETC fmt{};
        fmt.cfFormat = CF_HDROP;
        fmt.ptd = nullptr;
        fmt.dwAspect = DVASPECT_CONTENT;
        fmt.lindex = -1;
        fmt.tymed = TYMED_HGLOBAL;
        return SHCreateStdEnumFmtEtc(1, &fmt, pp_enum);
    }

    HRESULT STDMETHODCALLTYPE DAdvise(FORMATETC *, DWORD, IAdviseSink *, DWORD *) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }

    HRESULT STDMETHODCALLTYPE DUnadvise(DWORD) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }

    HRESULT STDMETHODCALLTYPE EnumDAdvise(IEnumSTATDATA **) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }

  private:
    std::atomic<LONG> ref_count_{1};
    std::vector<std::wstring> paths_;
};

class SyntheticDropSource final : public IDropSource {
  public:
    SyntheticDropSource(std::atomic<bool> *drop_ready, std::atomic<bool> *cancelled)
        : start_ms_(GetTickCount64()), drop_ready_(drop_ready), cancelled_(cancelled) {}

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppv) override {
        if (!ppv) {
            return E_POINTER;
        }
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IDropSource)) {
            *ppv = static_cast<IDropSource *>(this);
            AddRef();
            return S_OK;
        }
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(ref_count_.fetch_add(1, std::memory_order_relaxed) + 1);
    }

    ULONG STDMETHODCALLTYPE Release() override {
        ULONG next = static_cast<ULONG>(ref_count_.fetch_sub(1, std::memory_order_acq_rel) - 1);
        if (next == 0) {
            delete this;
        }
        return next;
    }

    HRESULT STDMETHODCALLTYPE QueryContinueDrag(BOOL escape_pressed, DWORD key_state) override {
        if (escape_pressed || cancelled_->load(std::memory_order_acquire)) {
            return DRAGDROP_S_CANCEL;
        }
        ULONGLONG elapsed = GetTickCount64() - start_ms_;
        if (elapsed > 1800) {
            return DRAGDROP_S_CANCEL;
        }
        if ((key_state & MK_LBUTTON) == 0) {
            if (drop_ready_->load(std::memory_order_acquire)) {
                return DRAGDROP_S_DROP;
            }
            if (elapsed > 350) {
                return DRAGDROP_S_DROP;
            }
        }
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE GiveFeedback(DWORD) override {
        return DRAGDROP_S_USEDEFAULTCURSORS;
    }

  private:
    std::atomic<LONG> ref_count_{1};
    ULONGLONG start_ms_;
    std::atomic<bool> *drop_ready_;
    std::atomic<bool> *cancelled_;
};

void send_mouse_flags(DWORD flags, LONG dx = 0, LONG dy = 0) {
    INPUT input{};
    input.type = INPUT_MOUSE;
    input.mi.dx = dx;
    input.mi.dy = dy;
    input.mi.dwFlags = flags;
    SendInput(1, &input, sizeof(INPUT));
}

void pump_messages_briefly(DWORD duration_ms) {
    ULONGLONG deadline = GetTickCount64() + duration_ms;
    MSG msg{};
    while (GetTickCount64() < deadline) {
        while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Sleep(2);
    }
}

HWND create_drop_proxy_window(int32_t x, int32_t y) {
    static const wchar_t *kClassName = L"RemotersOleDropProxyWindow";
    HINSTANCE instance = GetModuleHandleW(nullptr);
    WNDCLASSEXW existing{};
    if (!GetClassInfoExW(instance, kClassName, &existing)) {
        WNDCLASSEXW wc{};
        wc.cbSize = sizeof(wc);
        wc.lpfnWndProc = DefWindowProcW;
        wc.hInstance = instance;
        wc.lpszClassName = kClassName;
        RegisterClassExW(&wc);
    }
    HWND hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        kClassName,
        L"",
        WS_POPUP,
        x,
        y,
        1,
        1,
        nullptr,
        nullptr,
        instance,
        nullptr
    );
    if (hwnd) {
        SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    return hwnd;
}

uint8_t perform_ole_drop_on_sta(int32_t screen_x, int32_t screen_y, const std::vector<std::wstring> &paths) {
    HRESULT ole_hr = OleInitialize(nullptr);
    if (FAILED(ole_hr)) {
        return kWinDropFailed;
    }

    // Absorb the synthetic mouse-down on a 1x1 transparent proxy window so we never
    // inadvertently click a link/button inside the target application before DoDragDrop starts.
    HWND proxy = create_drop_proxy_window(screen_x, screen_y);
    SetCursorPos(screen_x, screen_y);
    send_mouse_flags(MOUSEEVENTF_LEFTDOWN);
    pump_messages_briefly(25);
    if (proxy) {
        DestroyWindow(proxy);
        proxy = nullptr;
    }

    std::atomic<bool> drop_ready{false};
    std::atomic<bool> cancelled{false};
    std::atomic<bool> left_up_sent{false};

    std::thread driver([screen_x, screen_y, &drop_ready, &left_up_sent]() {
        Sleep(45);
        SetCursorPos(screen_x + 1, screen_y);
        send_mouse_flags(MOUSEEVENTF_MOVE, 1, 0);
        Sleep(45);
        SetCursorPos(screen_x, screen_y);
        send_mouse_flags(MOUSEEVENTF_MOVE, -1, 0);
        Sleep(95);
        drop_ready.store(true, std::memory_order_release);
        send_mouse_flags(MOUSEEVENTF_LEFTUP);
        left_up_sent.store(true, std::memory_order_release);
    });

    auto *data_obj = new HDropDataObject(paths);
    auto *drop_source = new SyntheticDropSource(&drop_ready, &cancelled);
    DWORD effect = DROPEFFECT_NONE;
    HRESULT drop_hr = DoDragDrop(data_obj, drop_source, DROPEFFECT_COPY | DROPEFFECT_MOVE, &effect);

    cancelled.store(true, std::memory_order_release);
    if (driver.joinable()) {
        driver.join();
    }
    if (!left_up_sent.load(std::memory_order_acquire)) {
        send_mouse_flags(MOUSEEVENTF_LEFTUP);
    }

    drop_source->Release();
    data_obj->Release();
    OleUninitialize();

    if (drop_hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE) {
        return kWinDropOleAccepted;
    }
    return kWinDropOleRejected;
}

} // namespace

extern "C" {

void remoters_windows_file_buffer_free(void *ptr) {
    std::free(ptr);
}

bool remoters_windows_clipboard_read_files(char **out_buf, size_t *out_len) {
    if (!out_buf || !out_len) {
        return false;
    }
    *out_buf = nullptr;
    *out_len = 0;

    if (!IsClipboardFormatAvailable(CF_HDROP)) {
        return false;
    }
    if (!open_clipboard_with_retry()) {
        return false;
    }

    std::string packed;
    size_t count = 0;
    HANDLE handle = GetClipboardData(CF_HDROP);
    if (handle) {
        HDROP hdrop = static_cast<HDROP>(handle);
        UINT file_count = DragQueryFileW(hdrop, 0xFFFFFFFFu, nullptr, 0);
        for (UINT i = 0; i < file_count; ++i) {
            UINT needed = DragQueryFileW(hdrop, i, nullptr, 0);
            if (needed == 0) {
                continue;
            }
            std::wstring wide(static_cast<size_t>(needed) + 1, L'\0');
            if (DragQueryFileW(hdrop, i, &wide[0], needed + 1) > 0) {
                wide.resize(needed);
                std::string utf8 = wide_to_utf8(wide.c_str());
                if (!utf8.empty()) {
                    packed.append(utf8);
                    packed.push_back('\0');
                    count += 1;
                }
            }
        }
    }
    CloseClipboard();

    if (count == 0 || packed.empty()) {
        return false;
    }
    char *copy = static_cast<char *>(std::malloc(packed.size()));
    if (!copy) {
        return false;
    }
    std::memcpy(copy, packed.data(), packed.size());
    *out_buf = copy;
    *out_len = packed.size();
    return true;
}

bool remoters_windows_clipboard_write_files(const char *const *paths, size_t count) {
    if (!paths || count == 0) {
        return false;
    }
    std::vector<std::wstring> wide_paths;
    wide_paths.reserve(count);
    for (size_t i = 0; i < count; ++i) {
        if (!paths[i] || paths[i][0] == '\0') {
            continue;
        }
        std::wstring wide = utf8_to_wide(paths[i]);
        if (!wide.empty()) {
            wide_paths.push_back(std::move(wide));
        }
    }
    if (wide_paths.empty()) {
        return false;
    }
    HGLOBAL hmem = build_hdrop_global(wide_paths);
    if (!hmem) {
        return false;
    }
    if (!open_clipboard_with_retry()) {
        GlobalFree(hmem);
        return false;
    }
    if (!EmptyClipboard() || !SetClipboardData(CF_HDROP, hmem)) {
        CloseClipboard();
        GlobalFree(hmem);
        return false;
    }
    CloseClipboard();
    return true;
}

// Inspects the target window at (screen_x, screen_y) on Windows:
// - Returns 1 (Desktop) with Desktop path in `*out_folder_buf`
// - Returns 2 (Explorer) with active Explorer folder path in `*out_folder_buf`
// - Returns 3 (OLE accepted) after delivering staged files via genuine Win32 DoDragDrop
// - Returns 4 (OLE rejected) or 0 (failed) so caller can fall back cleanly to Downloads
uint8_t remoters_windows_deliver_drop(
    int32_t screen_x,
    int32_t screen_y,
    const char *const *paths,
    size_t count,
    char **out_folder_buf,
    size_t *out_folder_len
) {
    if (out_folder_buf) {
        *out_folder_buf = nullptr;
    }
    if (out_folder_len) {
        *out_folder_len = 0;
    }
    if (!paths || count == 0) {
        return kWinDropFailed;
    }

    std::vector<std::wstring> wide_paths;
    wide_paths.reserve(count);
    for (size_t i = 0; i < count; ++i) {
        if (!paths[i] || paths[i][0] == '\0') {
            continue;
        }
        std::wstring wide = utf8_to_wide(paths[i]);
        if (!wide.empty()) {
            wide_paths.push_back(std::move(wide));
        }
    }
    if (wide_paths.empty()) {
        return kWinDropFailed;
    }

    uint8_t result = kWinDropFailed;
    std::wstring folder_result;

    // Run COM/OLE inspection & DoDragDrop on a clean STA worker thread.
    std::thread worker([&]() {
        POINT pt{screen_x, screen_y};
        HWND hit = WindowFromPoint(pt);
        HWND root = hit ? GetAncestor(hit, GA_ROOT) : nullptr;
        std::wstring hit_class = window_class_name(hit);
        std::wstring parent_class = window_class_name(hit ? GetParent(hit) : nullptr);
        std::wstring root_class = window_class_name(root);

        if (root_class == L"CabinetWClass") {
            HRESULT hr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
            bool com_init = SUCCEEDED(hr);
            bool got_folder = query_explorer_folder_sta(root, folder_result);
            if (com_init) {
                CoUninitialize();
            }
            if (got_folder) {
                result = kWinDropExplorer;
                return;
            }
        }

        bool is_desktop =
            root_class == L"Progman" ||
            root_class == L"WorkerW" ||
            (root_class != L"CabinetWClass" &&
             (hit_class == L"SHELLDLL_DefView" ||
              (hit_class == L"SysListView32" && parent_class == L"SHELLDLL_DefView")));

        if (is_desktop) {
            if (query_desktop_folder(folder_result)) {
                result = kWinDropDesktop;
                return;
            }
        }

        result = perform_ole_drop_on_sta(screen_x, screen_y, wide_paths);
    });
    worker.join();

    if ((result == kWinDropDesktop || result == kWinDropExplorer) &&
        !folder_result.empty() &&
        out_folder_buf &&
        out_folder_len) {
        std::string utf8 = wide_to_utf8(folder_result.c_str());
        if (!utf8.empty()) {
            char *copy = static_cast<char *>(std::malloc(utf8.size()));
            if (copy) {
                std::memcpy(copy, utf8.data(), utf8.size());
                *out_folder_buf = copy;
                *out_folder_len = utf8.size();
            }
        }
    }

    return result;
}

} // extern "C"
