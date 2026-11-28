#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif

#include <windows.h>
#include <shellapi.h>
#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <string>
#include <thread>

typedef void (*remoters_tray_callback_t)(void *ctx, uint32_t command);

namespace {

constexpr UINT WM_TRAY_CALLBACK = WM_APP + 1;
constexpr UINT WM_TRAY_UPDATE = WM_APP + 2;

constexpr uint32_t CMD_SHOW_WINDOW = 1;
constexpr uint32_t CMD_TOGGLE_SHARING = 2;
constexpr uint32_t CMD_COPY_INVITE = 3;
constexpr uint32_t CMD_QUIT = 4;

constexpr UINT IDM_STATUS = 1000;
constexpr UINT IDM_OPEN = 1001;
constexpr UINT IDM_TOGGLE = 1002;
constexpr UINT IDM_COPY = 1003;
constexpr UINT IDM_QUIT = 1004;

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

struct TrayState {
    remoters_tray_callback_t callback = nullptr;
    void *ctx = nullptr;
    HWND hwnd = nullptr;
    NOTIFYICONDATAW nid{};
    bool icon_added = false;
    bool owns_icon = false;

    std::mutex mutex;
    bool sharing = false;
    std::wstring status_label = L"Status: Idle";
    std::wstring open_label = L"Open Remote.rs";
    std::wstring toggle_label = L"Start Sharing";
    std::wstring copy_label = L"Copy Address & Code";
    std::wstring quit_label = L"Quit Remote.rs";

    std::mutex init_mutex;
    std::condition_variable init_cv;
    bool init_done = false;
    bool init_ok = false;

    std::thread thread;
};

void emit_cmd(TrayState *state, uint32_t cmd) {
    if (state && state->callback) {
        state->callback(state->ctx, cmd);
    }
}

void update_tooltip(TrayState *state) {
    if (!state || !state->icon_added) {
        return;
    }
    std::wstring tip;
    {
        std::lock_guard<std::mutex> lock(state->mutex);
        tip = L"Remote.rs \u2014 " + state->status_label;
    }
    if (tip.size() >= sizeof(state->nid.szTip) / sizeof(WCHAR)) {
        tip.resize((sizeof(state->nid.szTip) / sizeof(WCHAR)) - 1);
    }
    wcsncpy_s(state->nid.szTip, tip.c_str(), _TRUNCATE);
    state->nid.uFlags = NIF_TIP;
    Shell_NotifyIconW(NIM_MODIFY, &state->nid);
}

void show_context_menu(TrayState *state) {
    if (!state || !state->hwnd) {
        return;
    }
    bool sharing = false;
    std::wstring status, open_lbl, toggle_lbl, copy_lbl, quit_lbl;
    {
        std::lock_guard<std::mutex> lock(state->mutex);
        sharing = state->sharing;
        status = state->status_label;
        open_lbl = state->open_label;
        toggle_lbl = state->toggle_label;
        copy_lbl = state->copy_label;
        quit_lbl = state->quit_label;
    }

    HMENU menu = CreatePopupMenu();
    if (!menu) {
        return;
    }
    AppendMenuW(menu, MF_STRING | MF_DISABLED | MF_GRAYED, IDM_STATUS, status.c_str());
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING, IDM_OPEN, open_lbl.c_str());
    AppendMenuW(menu, MF_STRING, IDM_TOGGLE, toggle_lbl.c_str());
    AppendMenuW(
        menu,
        sharing ? MF_STRING : (MF_STRING | MF_DISABLED | MF_GRAYED),
        IDM_COPY,
        copy_lbl.c_str()
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(menu, MF_STRING, IDM_QUIT, quit_lbl.c_str());

    POINT pt{};
    GetCursorPos(&pt);
    SetForegroundWindow(state->hwnd);
    BOOL selected = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        state->hwnd,
        nullptr
    );
    PostMessageW(state->hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    switch (static_cast<UINT>(selected)) {
        case IDM_OPEN:
            emit_cmd(state, CMD_SHOW_WINDOW);
            break;
        case IDM_TOGGLE:
            emit_cmd(state, CMD_TOGGLE_SHARING);
            break;
        case IDM_COPY:
            if (sharing) {
                emit_cmd(state, CMD_COPY_INVITE);
            }
            break;
        case IDM_QUIT:
            emit_cmd(state, CMD_QUIT);
            break;
        default:
            break;
    }
}

LRESULT CALLBACK tray_wnd_proc(HWND hwnd, UINT msg, WPARAM wParam, LPARAM lParam) {
    auto *state = reinterpret_cast<TrayState *>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    switch (msg) {
        case WM_NCCREATE: {
            auto *cs = reinterpret_cast<CREATESTRUCTW *>(lParam);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(cs->lpCreateParams));
            return TRUE;
        }
        case WM_TRAY_CALLBACK: {
            UINT event = LOWORD(static_cast<DWORD>(lParam));
            if (event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK) {
                emit_cmd(state, CMD_SHOW_WINDOW);
            } else if (event == WM_RBUTTONUP || event == WM_CONTEXTMENU) {
                show_context_menu(state);
            }
            return 0;
        }
        case WM_TRAY_UPDATE: {
            update_tooltip(state);
            return 0;
        }
        case WM_CLOSE: {
            if (state && state->icon_added) {
                Shell_NotifyIconW(NIM_DELETE, &state->nid);
                state->icon_added = false;
            }
            if (state && state->owns_icon && state->nid.hIcon) {
                DestroyIcon(state->nid.hIcon);
                state->nid.hIcon = nullptr;
            }
            DestroyWindow(hwnd);
            return 0;
        }
        case WM_DESTROY: {
            PostQuitMessage(0);
            return 0;
        }
        default:
            return DefWindowProcW(hwnd, msg, wParam, lParam);
    }
}

void tray_thread_main(TrayState *state) {
    HINSTANCE hInstance = GetModuleHandleW(nullptr);
    static std::atomic<uint32_t> class_seq{0};
    std::wstring class_name = L"RemotersTrayWnd_" + std::to_wstring(++class_seq);

    WNDCLASSEXW wc{};
    wc.cbSize = sizeof(wc);
    wc.lpfnWndProc = tray_wnd_proc;
    wc.hInstance = hInstance;
    wc.lpszClassName = class_name.c_str();
    if (!RegisterClassExW(&wc)) {
        std::lock_guard<std::mutex> lock(state->init_mutex);
        state->init_done = true;
        state->init_ok = false;
        state->init_cv.notify_one();
        return;
    }

    HWND hwnd = CreateWindowExW(
        0,
        class_name.c_str(),
        L"Remote.rs Tray",
        0,
        0,
        0,
        0,
        0,
        nullptr,
        nullptr,
        hInstance,
        state
    );
    if (!hwnd) {
        UnregisterClassW(class_name.c_str(), hInstance);
        std::lock_guard<std::mutex> lock(state->init_mutex);
        state->init_done = true;
        state->init_ok = false;
        state->init_cv.notify_one();
        return;
    }

    state->hwnd = hwnd;
    HICON icon = static_cast<HICON>(LoadImageW(
        hInstance,
        MAKEINTRESOURCEW(1),
        IMAGE_ICON,
        GetSystemMetrics(SM_CXSMICON),
        GetSystemMetrics(SM_CYSMICON),
        LR_DEFAULTCOLOR
    ));
    bool owns_icon = (icon != nullptr);
    if (!icon) {
        icon = LoadIconW(nullptr, IDI_APPLICATION);
    }

    state->nid = {};
    state->nid.cbSize = sizeof(NOTIFYICONDATAW);
    state->nid.hWnd = hwnd;
    state->nid.uID = 1;
    state->nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    state->nid.uCallbackMessage = WM_TRAY_CALLBACK;
    state->nid.hIcon = icon;
    state->owns_icon = owns_icon;
    wcsncpy_s(state->nid.szTip, L"Remote.rs", _TRUNCATE);

    bool added = Shell_NotifyIconW(NIM_ADD, &state->nid) == TRUE;
    state->icon_added = added;

    {
        std::lock_guard<std::mutex> lock(state->init_mutex);
        state->init_done = true;
        state->init_ok = added;
        state->init_cv.notify_one();
    }

    if (!added) {
        if (owns_icon && icon) {
            DestroyIcon(icon);
        }
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.c_str(), hInstance);
        return;
    }

    MSG msg;
    while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    UnregisterClassW(class_name.c_str(), hInstance);
}

}  // namespace

extern "C" {

void *remoters_windows_tray_create(remoters_tray_callback_t cb, void *ctx) {
    auto *state = new TrayState();
    state->callback = cb;
    state->ctx = ctx;
    state->thread = std::thread(tray_thread_main, state);

    {
        std::unique_lock<std::mutex> lock(state->init_mutex);
        state->init_cv.wait(lock, [state] { return state->init_done; });
    }
    if (!state->init_ok) {
        if (state->thread.joinable()) {
            state->thread.join();
        }
        delete state;
        return nullptr;
    }
    return state;
}

void remoters_windows_tray_update(
    void *handle,
    bool sharing,
    const char *status_utf8,
    const char *open_utf8,
    const char *toggle_utf8,
    const char *copy_utf8,
    const char *quit_utf8
) {
    if (!handle) {
        return;
    }
    auto *state = static_cast<TrayState *>(handle);
    {
        std::lock_guard<std::mutex> lock(state->mutex);
        state->sharing = sharing;
        state->status_label = utf8_to_wide(status_utf8);
        state->open_label = utf8_to_wide(open_utf8);
        state->toggle_label = utf8_to_wide(toggle_utf8);
        state->copy_label = utf8_to_wide(copy_utf8);
        state->quit_label = utf8_to_wide(quit_utf8);
    }
    if (state->hwnd) {
        PostMessageW(state->hwnd, WM_TRAY_UPDATE, 0, 0);
    }
}

void remoters_windows_tray_destroy(void *handle) {
    if (!handle) {
        return;
    }
    auto *state = static_cast<TrayState *>(handle);
    if (state->hwnd) {
        PostMessageW(state->hwnd, WM_CLOSE, 0, 0);
    }
    if (state->thread.joinable()) {
        state->thread.join();
    }
    delete state;
}

void remoters_windows_hide_window(intptr_t hwnd_val) {
    HWND hwnd = reinterpret_cast<HWND>(hwnd_val);
    if (hwnd && IsWindow(hwnd)) {
        ShowWindow(hwnd, SW_HIDE);
    }
}

void remoters_windows_show_window(intptr_t hwnd_val) {
    HWND hwnd = reinterpret_cast<HWND>(hwnd_val);
    if (hwnd && IsWindow(hwnd)) {
        ShowWindow(hwnd, IsIconic(hwnd) ? SW_RESTORE : SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

}  // extern "C"
