/* Thin C11 Win32 desktop window + input shim for OpenARK Blood Mod Studio (`--window`).
 * Provides HWND/HINSTANCE creation, non-blocking message pumping, mouse orbit/pan/zoom deltas,
 * one-shot keyboard action flags (Space, [, ], F, C, N/Right, P/Left, R, Esc), and live title updates.
 * On non-Windows hosts compiles as clean no-op stubs returning -1 so Linux check/test stays green. */
#include <stdint.h>
#include <stddef.h>
#include <string.h>

/* Packed 48-byte input snapshot layout shared with Blood (`viewport.blood`):
 *   0..4:   int32  closed
 *   4..8:   uint32 width
 *   8..12:  uint32 height
 *   12..16: int32  resized
 *   16..20: float  orbit_dx
 *   20..24: float  orbit_dy
 *   24..28: float  pan_dx
 *   28..32: float  pan_dy
 *   32..36: float  scroll_delta
 *   36..40: uint32 key_flags
 *   40..44: int32  mouse_x
 *   44..48: int32  mouse_y
 */
#define KEY_FLAG_PLAY_PAUSE (1u << 0)
#define KEY_FLAG_ANIM_PREV  (1u << 1)
#define KEY_FLAG_ANIM_NEXT  (1u << 2)
#define KEY_FLAG_FX_CYCLE   (1u << 3)
#define KEY_FLAG_ASSET_NEXT (1u << 4)
#define KEY_FLAG_ASSET_PREV (1u << 5)
#define KEY_FLAG_CAM_RESET  (1u << 6)
#define KEY_FLAG_COLOR_CYCLE (1u << 7)

typedef struct {
    int32_t closed;
    uint32_t width;
    uint32_t height;
    int32_t resized;
    float orbit_dx;
    float orbit_dy;
    float pan_dx;
    float pan_dy;
    float scroll_delta;
    uint32_t key_flags;
    int32_t mouse_x;
    int32_t mouse_y;
} StudioWinInput;

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#include <windowsx.h>

static HINSTANCE g_hinst = NULL;
static HWND g_hwnd = NULL;
static int g_class_registered = 0;
static int g_lmb_down = 0;
static int g_rmb_down = 0;
static int g_last_x = 0;
static int g_last_y = 0;
static StudioWinInput g_inp;

static LRESULT CALLBACK studio_wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_CLOSE:
        g_inp.closed = 1;
        DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        g_inp.closed = 1;
        g_hwnd = NULL;
        PostQuitMessage(0);
        return 0;
    case WM_SIZE: {
        uint32_t w = (uint32_t)LOWORD(lp);
        uint32_t h = (uint32_t)HIWORD(lp);
        if (w > 0 && h > 0 && (w != g_inp.width || h != g_inp.height)) {
            g_inp.width = w;
            g_inp.height = h;
            g_inp.resized = 1;
        }
        return 0;
    }
    case WM_LBUTTONDOWN:
        g_lmb_down = 1;
        g_last_x = GET_X_LPARAM(lp);
        g_last_y = GET_Y_LPARAM(lp);
        g_inp.mouse_x = g_last_x;
        g_inp.mouse_y = g_last_y;
        SetCapture(hwnd);
        return 0;
    case WM_LBUTTONUP:
        g_lmb_down = 0;
        if (!g_rmb_down) ReleaseCapture();
        return 0;
    case WM_RBUTTONDOWN:
        g_rmb_down = 1;
        g_last_x = GET_X_LPARAM(lp);
        g_last_y = GET_Y_LPARAM(lp);
        g_inp.mouse_x = g_last_x;
        g_inp.mouse_y = g_last_y;
        SetCapture(hwnd);
        return 0;
    case WM_RBUTTONUP:
        g_rmb_down = 0;
        if (!g_lmb_down) ReleaseCapture();
        return 0;
    case WM_MOUSEMOVE: {
        int x = GET_X_LPARAM(lp);
        int y = GET_Y_LPARAM(lp);
        int dx = x - g_last_x;
        int dy = y - g_last_y;
        g_last_x = x;
        g_last_y = y;
        g_inp.mouse_x = x;
        g_inp.mouse_y = y;
        if (g_lmb_down) {
            g_inp.orbit_dx += (float)dx;
            g_inp.orbit_dy += (float)dy;
        }
        if (g_rmb_down) {
            g_inp.pan_dx += (float)dx;
            g_inp.pan_dy += (float)dy;
        }
        return 0;
    }
    case WM_MOUSEWHEEL: {
        short delta = GET_WHEEL_DELTA_WPARAM(wp);
        g_inp.scroll_delta += (float)delta / 120.0f;
        return 0;
    }
    case WM_KEYDOWN: {
        int is_repeat = ((lp & (1 << 30)) != 0);
        if (!is_repeat) {
            switch (wp) {
            case VK_SPACE:
                g_inp.key_flags |= KEY_FLAG_PLAY_PAUSE;
                break;
            case VK_OEM_4: /* '[' */
                g_inp.key_flags |= KEY_FLAG_ANIM_PREV;
                break;
            case VK_OEM_6: /* ']' */
                g_inp.key_flags |= KEY_FLAG_ANIM_NEXT;
                break;
            case 'F':
                g_inp.key_flags |= KEY_FLAG_FX_CYCLE;
                break;
            case 'C':
                g_inp.key_flags |= KEY_FLAG_COLOR_CYCLE;
                break;
            case 'N':
            case VK_RIGHT:
            case VK_DOWN:
                g_inp.key_flags |= KEY_FLAG_ASSET_NEXT;
                break;
            case 'P':
            case VK_LEFT:
            case VK_UP:
                g_inp.key_flags |= KEY_FLAG_ASSET_PREV;
                break;
            case 'R':
                g_inp.key_flags |= KEY_FLAG_CAM_RESET;
                break;
            case VK_ESCAPE:
                g_inp.closed = 1;
                break;
            default:
                break;
            }
        }
        return 0;
    }
    default:
        return DefWindowProcA(hwnd, msg, wp, lp);
    }
}

int32_t studio_win_create(uint32_t width, uint32_t height, const uint8_t *title, size_t title_len) {
    if (width == 0 || height == 0) return -1;
    memset(&g_inp, 0, sizeof(g_inp));
    g_inp.width = width;
    g_inp.height = height;
    g_lmb_down = 0;
    g_rmb_down = 0;

    g_hinst = GetModuleHandleA(NULL);
    const char *cls_name = "OpenARKBloodStudioViewportClass";
    if (!g_class_registered) {
        WNDCLASSEXA wc;
        memset(&wc, 0, sizeof(wc));
        wc.cbSize = sizeof(wc);
        wc.style = CS_HREDRAW | CS_VREDRAW | CS_OWNDC;
        wc.lpfnWndProc = studio_wnd_proc;
        wc.hInstance = g_hinst;
        wc.hCursor = LoadCursorA(NULL, IDC_ARROW);
        wc.lpszClassName = cls_name;
        if (!RegisterClassExA(&wc)) {
            DWORD err = GetLastError();
            if (err != ERROR_CLASS_ALREADY_EXISTS) return -2;
        }
        g_class_registered = 1;
    }

    char tbuf[512];
    size_t copy_n = title && title_len > 0 ? title_len : 0;
    if (copy_n >= sizeof(tbuf)) copy_n = sizeof(tbuf) - 1;
    if (copy_n > 0) {
        memcpy(tbuf, title, copy_n);
        tbuf[copy_n] = '\0';
    } else {
        strcpy(tbuf, "OpenARK Blood Mod Studio");
    }

    RECT rc = { 0, 0, (LONG)width, (LONG)height };
    DWORD style = WS_OVERLAPPEDWINDOW;
    AdjustWindowRect(&rc, style, FALSE);

    g_hwnd = CreateWindowExA(
        0,
        cls_name,
        tbuf,
        style,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        rc.right - rc.left,
        rc.bottom - rc.top,
        NULL,
        NULL,
        g_hinst,
        NULL
    );
    if (!g_hwnd) return -3;

    ShowWindow(g_hwnd, SW_SHOW);
    UpdateWindow(g_hwnd);
    return 0;
}

uint64_t studio_win_hinstance(void) {
    return (uint64_t)(uintptr_t)g_hinst;
}

uint64_t studio_win_hwnd(void) {
    return (uint64_t)(uintptr_t)g_hwnd;
}

int32_t studio_win_poll(uint8_t *out, size_t out_len) {
    if (!out || out_len < sizeof(StudioWinInput)) return -1;
    MSG msg;
    while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) {
        if (msg.message == WM_QUIT) {
            g_inp.closed = 1;
        }
        TranslateMessage(&msg);
        DispatchMessageA(&msg);
    }
    memcpy(out, &g_inp, sizeof(StudioWinInput));
    /* Reset per-frame deltas and one-shot flags */
    g_inp.resized = 0;
    g_inp.orbit_dx = 0.0f;
    g_inp.orbit_dy = 0.0f;
    g_inp.pan_dx = 0.0f;
    g_inp.pan_dy = 0.0f;
    g_inp.scroll_delta = 0.0f;
    g_inp.key_flags = 0u;
    return g_inp.closed ? 1 : 0;
}

int32_t studio_win_set_title(const uint8_t *title, size_t title_len) {
    if (!g_hwnd || !title) return -1;
    char tbuf[512];
    size_t copy_n = title_len;
    if (copy_n >= sizeof(tbuf)) copy_n = sizeof(tbuf) - 1;
    memcpy(tbuf, title, copy_n);
    tbuf[copy_n] = '\0';
    return SetWindowTextA(g_hwnd, tbuf) ? 0 : -2;
}

int32_t studio_win_destroy(void) {
    if (g_hwnd) {
        DestroyWindow(g_hwnd);
        g_hwnd = NULL;
    }
    g_lmb_down = 0;
    g_rmb_down = 0;
    return 0;
}

#else

int32_t studio_win_create(uint32_t width, uint32_t height, const uint8_t *title, size_t title_len) {
    (void)width; (void)height; (void)title; (void)title_len;
    return -1;
}

uint64_t studio_win_hinstance(void) { return 0; }
uint64_t studio_win_hwnd(void) { return 0; }

int32_t studio_win_poll(uint8_t *out, size_t out_len) {
    if (out && out_len >= sizeof(StudioWinInput)) {
        memset(out, 0, sizeof(StudioWinInput));
    }
    return -1;
}

int32_t studio_win_set_title(const uint8_t *title, size_t title_len) {
    (void)title; (void)title_len;
    return -1;
}

int32_t studio_win_destroy(void) { return 0; }

#endif
