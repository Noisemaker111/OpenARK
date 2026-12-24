/* Thin C11 Win32 interactive window host for OpenARK Blood Client (`--window`).
 * Provides WASD + Space/Ctrl/Shift movement, mouse-drag look, resize events, and
 * clean Escape / WM_CLOSE shutdown. Non-Windows builds expose harmless stubs so
 * cross-platform Blood checks/tests link cleanly without platform ifdefs in Blood. */
#include <stdint.h>
#include <stddef.h>
#include <string.h>

/* Input state buffer packed into 40 bytes (10 x i32 LE; first 24 bytes backwards compatible):
 *   [0] running (1=open, 0=closed)
 *   [1] width
 *   [2] height
 *   [3] key_mask (bit0=W, bit1=S, bit2=A, bit3=D, bit4=Space, bit5=Ctrl/Q, bit6=Shift,
 *                 bit7=RMouse, bit8..16=1..9, bit17=I, bit18=C, bit19=Tab,
 *                 bit20=E mount/dismount, bit21=LMouse primary fire/harvest, bit22=0)
 *   [4] mouse_dx (pixels since last poll)
 *   [5] mouse_dy (pixels since last poll)
 *   [6] mouse_x (client-area cursor X in pixels)
 *   [7] mouse_y (client-area cursor Y in pixels)
 *   [8] lmb_clicks (0=none, 1=single click, 2=double click since last poll)
 *   [9] wheel_delta (scroll notches since last poll, +up / -down) */

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

typedef struct {
    HINSTANCE hinst;
    HWND hwnd;
    int32_t running;
    int32_t width;
    int32_t height;
    int32_t key_mask;
    int32_t key_latched;
    int32_t mouse_dx;
    int32_t mouse_dy;
    int32_t drag_active;
    int32_t last_mx;
    int32_t last_my;
    int32_t mouse_x;
    int32_t mouse_y;
    int32_t lmb_clicks;
    int32_t wheel_delta;
    int32_t ui_cursor_unlocked;
} WinState;

static WinState g_win;

static int32_t vk_to_bit(WPARAM vk) {
    if (vk == 'W' || vk == VK_UP)    return 1 << 0;
    if (vk == 'S' || vk == VK_DOWN)  return 1 << 1;
    if (vk == 'A' || vk == VK_LEFT)  return 1 << 2;
    if (vk == 'D' || vk == VK_RIGHT) return 1 << 3;
    if (vk == VK_SPACE)              return 1 << 4;
    if (vk == VK_CONTROL || vk == 'Q') return 1 << 5;
    if (vk == VK_SHIFT)              return 1 << 6;
    if (vk >= '1' && vk <= '9')      return 1 << (8 + (int32_t)(vk - '1'));
    if (vk == '0')                   return 1 << 22;
    if (vk == 'I')                   return 1 << 17;
    if (vk == 'C')                   return 1 << 18;
    if (vk == VK_TAB)                return 1 << 19;
    if (vk == 'E')                   return 1 << 20;
    if (vk == 'F')                   return 1 << 23;
    return 0;
}

static void clear_all_inputs(void) {
    g_win.key_mask = 0;
    g_win.key_latched = 0;
    g_win.drag_active = 0;
    g_win.mouse_dx = 0;
    g_win.mouse_dy = 0;
}

static LRESULT CALLBACK ark_wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
        case WM_CLOSE:
        case WM_DESTROY:
            clear_all_inputs();
            g_win.running = 0;
            PostQuitMessage(0);
            return 0;
        case WM_SIZE: {
            int32_t w = (int32_t)(lp & 0xFFFFu);
            int32_t h = (int32_t)((lp >> 16) & 0xFFFFu);
            if (w > 0 && h > 0) {
                g_win.width = w;
                g_win.height = h;
            }
            return 0;
        }
        case WM_KEYDOWN:
            if (wp == VK_ESCAPE) {
                clear_all_inputs();
                g_win.running = 0;
                PostMessageA(hwnd, WM_CLOSE, 0, 0);
                return 0;
            }
            {
                int32_t bit = vk_to_bit(wp);
                g_win.key_mask |= bit;
                g_win.key_latched |= bit;
            }
            return 0;
        case WM_KEYUP:
            g_win.key_mask &= ~vk_to_bit(wp);
            return 0;
        case WM_RBUTTONDOWN:
            g_win.drag_active = 1;
            g_win.key_mask |= (1 << 7);
            g_win.last_mx = (int16_t)(lp & 0xFFFFu);
            g_win.last_my = (int16_t)((lp >> 16) & 0xFFFFu);
            SetCapture(hwnd);
            return 0;
        case WM_RBUTTONUP:
            g_win.drag_active = 0;
            g_win.key_mask &= ~(1 << 7);
            if (GetCapture() == hwnd) ReleaseCapture();
            return 0;
        case WM_LBUTTONDOWN:
            g_win.key_mask |= (1 << 21);
            g_win.key_latched |= (1 << 21);
            g_win.mouse_x = (int16_t)(lp & 0xFFFFu);
            g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu);
            if (g_win.lmb_clicks < 1) g_win.lmb_clicks = 1;
            return 0;
        case WM_LBUTTONDBLCLK:
            g_win.key_mask |= (1 << 21);
            g_win.key_latched |= (1 << 21);
            g_win.mouse_x = (int16_t)(lp & 0xFFFFu);
            g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu);
            g_win.lmb_clicks = 2;
            return 0;
        case WM_LBUTTONUP:
            g_win.key_mask &= ~(1 << 21);
            g_win.mouse_x = (int16_t)(lp & 0xFFFFu);
            g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu);
            return 0;
        case WM_MOUSEWHEEL: {
            int16_t dz = (int16_t)HIWORD(wp);
            g_win.wheel_delta += (int32_t)(dz / 120);
            return 0;
        }
        case WM_MOUSEMOVE: {
            int32_t mx = (int16_t)(lp & 0xFFFFu);
            int32_t my = (int16_t)((lp >> 16) & 0xFFFFu);
            g_win.mouse_x = mx;
            g_win.mouse_y = my;
            if (g_win.drag_active) {
                g_win.mouse_dx += (mx - g_win.last_mx);
                g_win.mouse_dy += (my - g_win.last_my);
                g_win.last_mx = mx;
                g_win.last_my = my;
            }
            return 0;
        }
        case WM_KILLFOCUS:
        case WM_CAPTURECHANGED:
            clear_all_inputs();
            if (msg == WM_KILLFOCUS && GetCapture() == hwnd) ReleaseCapture();
            return 0;
        case WM_ACTIVATEAPP:
            if (wp == FALSE) {
                clear_all_inputs();
                if (GetCapture() == hwnd) ReleaseCapture();
            }
            return 0;
        default:
            return DefWindowProcA(hwnd, msg, wp, lp);
    }
}

int32_t ark_win32_create(uint32_t width, uint32_t height, const uint8_t *title, size_t title_len) {
    memset(&g_win, 0, sizeof(g_win));
    HINSTANCE hi = GetModuleHandleA(NULL);
    WNDCLASSA wc;
    memset(&wc, 0, sizeof(wc));
    wc.style = CS_DBLCLKS;
    wc.lpfnWndProc = ark_wnd_proc;
    wc.hInstance = hi;
    wc.lpszClassName = "OpenArkBloodClientWnd";
    wc.hCursor = LoadCursorA(NULL, IDC_ARROW);
    RegisterClassA(&wc);

    char tbuf[256];
    size_t n = title_len < sizeof(tbuf) - 1 ? title_len : sizeof(tbuf) - 1;
    if (title && n > 0) memcpy(tbuf, title, n);
    tbuf[n] = '\0';
    if (n == 0) memcpy(tbuf, "OpenARK Blood Client", 21);

    RECT rc = { 0, 0, (LONG)width, (LONG)height };
    AdjustWindowRect(&rc, WS_OVERLAPPEDWINDOW, FALSE);
    HWND hwnd = CreateWindowExA(
        0,
        "OpenArkBloodClientWnd",
        tbuf,
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        CW_USEDEFAULT, CW_USEDEFAULT,
        rc.right - rc.left, rc.bottom - rc.top,
        NULL, NULL, hi, NULL
    );
    if (!hwnd) return -1;
    g_win.hinst = hi;
    g_win.hwnd = hwnd;
    g_win.running = 1;
    g_win.width = (int32_t)width;
    g_win.height = (int32_t)height;
    ShowWindow(hwnd, SW_SHOW);
    UpdateWindow(hwnd);
    return 0;
}

uint64_t ark_win32_hinstance(void) { return (uint64_t)(uintptr_t)g_win.hinst; }
uint64_t ark_win32_hwnd(void)      { return (uint64_t)(uintptr_t)g_win.hwnd; }

int32_t ark_win32_set_cursor_mode(int32_t ui_unlocked) {
    g_win.ui_cursor_unlocked = ui_unlocked ? 1 : 0;
    if (ui_unlocked && g_win.hwnd) {
        if (GetCapture() == g_win.hwnd) ReleaseCapture();
        g_win.drag_active = 0;
        SetCursor(LoadCursorA(NULL, IDC_ARROW));
    }
    return 0;
}

int32_t ark_win32_poll(uint8_t *out_state, size_t out_len) {
    if (!g_win.hwnd || !out_state || out_len < 24u) return 0;
    MSG msg;
    while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) {
        if (msg.message == WM_QUIT) {
            g_win.running = 0;
        }
        TranslateMessage(&msg);
        DispatchMessageA(&msg);
    }
    int32_t packed[10] = {
        g_win.running,
        g_win.width,
        g_win.height,
        g_win.key_mask | g_win.key_latched,
        g_win.mouse_dx,
        g_win.mouse_dy,
        g_win.mouse_x,
        g_win.mouse_y,
        g_win.lmb_clicks,
        g_win.wheel_delta,
    };
    g_win.key_latched = 0;
    g_win.mouse_dx = 0;
    g_win.mouse_dy = 0;
    g_win.lmb_clicks = 0;
    g_win.wheel_delta = 0;
    size_t copy_n = out_len >= 40u ? 40u : 24u;
    memcpy(out_state, packed, copy_n);
    return g_win.running;
}

int32_t ark_win32_destroy(void) {
    if (g_win.hwnd) {
        DestroyWindow(g_win.hwnd);
        g_win.hwnd = NULL;
    }
    g_win.running = 0;
    return 0;
}

#else

int32_t ark_win32_create(uint32_t width, uint32_t height, const uint8_t *title, size_t title_len) {
    (void)width; (void)height; (void)title; (void)title_len;
    return -99;
}
uint64_t ark_win32_hinstance(void) { return 0; }
uint64_t ark_win32_hwnd(void)      { return 0; }
int32_t ark_win32_set_cursor_mode(int32_t ui_unlocked) {
    (void)ui_unlocked;
    return 0;
}
int32_t ark_win32_poll(uint8_t *out_state, size_t out_len) {
    if (out_state && out_len >= 40u) memset(out_state, 0, 40u);
    else if (out_state && out_len >= 24u) memset(out_state, 0, 24u);
    return 0;
}
int32_t ark_win32_destroy(void) { return 0; }

#endif
