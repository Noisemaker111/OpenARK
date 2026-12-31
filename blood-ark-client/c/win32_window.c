/* Thin C11 Win32 interactive window host for OpenARK Blood Client (`--window`). */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

typedef struct {
    HINSTANCE hinst; HWND hwnd;
    int32_t running, width, height, key_mask, key_latched, mouse_dx, mouse_dy, drag_active;
    int32_t last_mx, last_my, mouse_x, mouse_y, lmb_clicks, wheel_delta, ui_cursor_unlocked, chat_mode;
    uint8_t text_buf[128]; int32_t text_len;
    uint32_t event_buf[64]; int32_t event_len;
} WinState;
static WinState g_win;

/* Ordered keyboard event stream: key-downs carry the virtual key, WM_CHAR carries
   WIN_EVENT_CHAR | code unit. This keeps arrows/Backspace/Enter in the same order as chars. */
static void push_event(uint32_t event) {
    if (g_win.event_len < 64) g_win.event_buf[g_win.event_len++] = event;
}

static int32_t vk_to_bit(WPARAM vk) {
    if (vk == 'W' || vk == VK_UP) return 1 << 0;
    if (vk == 'S' || vk == VK_DOWN) return 1 << 1;
    if (vk == 'A' || vk == VK_LEFT) return 1 << 2;
    if (vk == 'D' || vk == VK_RIGHT) return 1 << 3;
    if (vk == VK_SPACE) return 1 << 4;
    if (vk == VK_CONTROL || vk == 'Q') return 1 << 5;
    if (vk == VK_SHIFT) return 1 << 6;
    if (vk >= '1' && vk <= '9') return 1 << (8 + (int32_t)(vk - '1'));
    if (vk == '0') return 1 << 22;
    if (vk == 'I') return 1 << 17;
    if (vk == 'C') return 1 << 18;
    if (vk == VK_TAB) return 1 << 19;
    if (vk == 'E') return 1 << 20;
    if (vk == 'F') return 1 << 23;
    if (vk == VK_RETURN) return 1 << 24;
    if (vk == 'T') return 1 << 25;
    if (vk == 'O') return 1 << 26;
    if (vk == 'J') return 1 << 27; if (vk == 'U') return 1 << 28;
    if (vk == 0xBA) return 1 << 29; if (vk == 0xBD) return 1 << 30; if (vk == 'M') return (int32_t)(1u << 31);
    return 0;
}

static void clear_all_inputs(void) { g_win.key_mask = g_win.key_latched = g_win.drag_active = g_win.mouse_dx = g_win.mouse_dy = 0; g_win.event_len = 0; }

/* A held H is told as text: 'H' when it goes down, 'h' when it comes up. */
static void h_released(void) { if (!g_win.chat_mode && g_win.text_len < 128) g_win.text_buf[g_win.text_len++] = 'h'; }

static LRESULT CALLBACK ark_wnd_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
        case WM_CLOSE: case WM_DESTROY: clear_all_inputs(); g_win.running = 0; PostQuitMessage(0); return 0;
        case WM_SIZE: { int32_t w = (int32_t)(lp & 0xFFFFu), h = (int32_t)((lp >> 16) & 0xFFFFu); if (w > 0 && h > 0) { g_win.width = w; g_win.height = h; } return 0; }
        case WM_KEYDOWN:
            push_event((uint32_t)wp);
            if (g_win.chat_mode) {
                if (wp == VK_ESCAPE || wp == VK_RETURN || wp == VK_BACK) {
                    uint8_t ch = (wp == VK_ESCAPE) ? 27u : (wp == VK_RETURN ? 13u : 8u);
                    if (g_win.text_len < 128) g_win.text_buf[g_win.text_len++] = ch;
                }
                return 0;
            }
            if (wp == VK_ESCAPE || wp == 'K' || wp == 'X' || wp == 'H' || wp == 'Z' || wp == VK_F3) { uint8_t ch = (wp == VK_ESCAPE) ? 27u : (wp == VK_F3 ? 3u : (uint8_t)wp); if (g_win.text_len < 128) g_win.text_buf[g_win.text_len++] = ch; return 0; }
            { int32_t b = vk_to_bit(wp); g_win.key_mask |= b; g_win.key_latched |= b; } return 0;
        case WM_CHAR:
            if (g_win.chat_mode && wp >= 32u && wp < 127u) {
                push_event(0x80000000u | (uint32_t)wp);
                if (g_win.text_len < 128) g_win.text_buf[g_win.text_len++] = (uint8_t)wp;
            }
            return 0;
        case WM_KEYUP: if (wp == 'H') h_released(); g_win.key_mask &= ~vk_to_bit(wp); return 0;
        case WM_RBUTTONDOWN: g_win.drag_active = 1; g_win.key_mask |= (1 << 7); g_win.last_mx = (int16_t)(lp & 0xFFFFu); g_win.last_my = (int16_t)((lp >> 16) & 0xFFFFu); SetCapture(hwnd); return 0;
        case WM_RBUTTONUP: g_win.drag_active = 0; g_win.key_mask &= ~(1 << 7); if (GetCapture() == hwnd) ReleaseCapture(); return 0;
        case WM_LBUTTONDOWN: g_win.key_mask |= (1 << 21); g_win.key_latched |= (1 << 21); g_win.mouse_x = (int16_t)(lp & 0xFFFFu); g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu); if (g_win.lmb_clicks < 1) g_win.lmb_clicks = 1; return 0;
        case WM_LBUTTONDBLCLK: g_win.key_mask |= (1 << 21); g_win.key_latched |= (1 << 21); g_win.mouse_x = (int16_t)(lp & 0xFFFFu); g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu); g_win.lmb_clicks = 2; return 0;
        case WM_LBUTTONUP: g_win.key_mask &= ~(1 << 21); g_win.mouse_x = (int16_t)(lp & 0xFFFFu); g_win.mouse_y = (int16_t)((lp >> 16) & 0xFFFFu); return 0;
        case WM_MOUSEWHEEL: g_win.wheel_delta += (int32_t)((int16_t)HIWORD(wp) / 120); return 0;
        case WM_MOUSEMOVE: {
            int32_t mx = (int16_t)(lp & 0xFFFFu), my = (int16_t)((lp >> 16) & 0xFFFFu);
            g_win.mouse_x = mx; g_win.mouse_y = my;
            if (g_win.drag_active) { g_win.mouse_dx += mx - g_win.last_mx; g_win.mouse_dy += my - g_win.last_my; g_win.last_mx = mx; g_win.last_my = my; }
            return 0;
        }
        case WM_KILLFOCUS: case WM_CAPTURECHANGED: clear_all_inputs(); if (msg == WM_KILLFOCUS) h_released(); if (msg == WM_KILLFOCUS && GetCapture() == hwnd) ReleaseCapture(); return 0;
        case WM_ACTIVATEAPP: if (wp == FALSE) { clear_all_inputs(); if (GetCapture() == hwnd) ReleaseCapture(); } return 0;
        default: return DefWindowProcA(hwnd, msg, wp, lp);
    }
}

int32_t ark_win32_create(uint32_t width, uint32_t height, const uint8_t *title, size_t title_len) {
    memset(&g_win, 0, sizeof(g_win));
    HINSTANCE hi = GetModuleHandleA(NULL);
    WNDCLASSA wc; memset(&wc, 0, sizeof(wc));
    wc.style = CS_DBLCLKS; wc.lpfnWndProc = ark_wnd_proc; wc.hInstance = hi;
    wc.lpszClassName = "OpenArkBloodClientWnd"; wc.hCursor = LoadCursorA(NULL, IDC_ARROW);
    RegisterClassA(&wc);
    char tbuf[256]; size_t n = title_len < sizeof(tbuf) - 1 ? title_len : sizeof(tbuf) - 1;
    if (title && n > 0) memcpy(tbuf, title, n);
    tbuf[n] = '\0'; if (n == 0) memcpy(tbuf, "OpenARK Blood Client", 21);
    RECT rc = { 0, 0, (LONG)width, (LONG)height }; AdjustWindowRect(&rc, WS_OVERLAPPEDWINDOW, FALSE);
    HWND hwnd = CreateWindowExA(0, "OpenArkBloodClientWnd", tbuf, WS_OVERLAPPEDWINDOW | WS_VISIBLE, CW_USEDEFAULT, CW_USEDEFAULT, rc.right - rc.left, rc.bottom - rc.top, NULL, NULL, hi, NULL);
    if (!hwnd) return -1;
    g_win.hinst = hi; g_win.hwnd = hwnd; g_win.running = 1; g_win.width = (int32_t)width; g_win.height = (int32_t)height;
    ShowWindow(hwnd, SW_SHOW); UpdateWindow(hwnd);
    return 0;
}

uint64_t ark_win32_hinstance(void) { return (uint64_t)(uintptr_t)g_win.hinst; }
uint64_t ark_win32_hwnd(void) { return (uint64_t)(uintptr_t)g_win.hwnd; }
int32_t ark_win32_set_cursor_mode(int32_t u) {
    g_win.ui_cursor_unlocked = u ? 1 : 0;
    if (u && g_win.hwnd) { if (GetCapture() == g_win.hwnd) ReleaseCapture(); g_win.drag_active = 0; SetCursor(LoadCursorA(NULL, IDC_ARROW)); }
    return 0;
}
int32_t ark_win32_poll(uint8_t *out_state, size_t out_len) {
    if (!g_win.hwnd || !out_state || out_len < 24u) return 0;
    MSG msg;
    while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) { if (msg.message == WM_QUIT) g_win.running = 0; TranslateMessage(&msg); DispatchMessageA(&msg); }
    int32_t p[10] = { g_win.running, g_win.width, g_win.height, g_win.key_mask | g_win.key_latched, g_win.mouse_dx, g_win.mouse_dy, g_win.mouse_x, g_win.mouse_y, g_win.lmb_clicks, g_win.wheel_delta };
    g_win.key_latched = g_win.mouse_dx = g_win.mouse_dy = g_win.lmb_clicks = g_win.wheel_delta = 0;
    memcpy(out_state, p, out_len >= 40u ? 40u : 24u);
    return g_win.running;
}
/* @derived FWindowsApplication::ProcessMessage */
int32_t ark_win32_set_chat_mode(int32_t active) {
    g_win.chat_mode = active ? 1 : 0;
    if (g_win.chat_mode) { g_win.key_mask = 0; g_win.key_latched = 0; }
    else { g_win.text_len = 0; }
    return 0;
}
/* @derived FWindowsApplication::ProcessMessage */
int32_t ark_win32_poll_text(uint8_t *out, size_t max_len) {
    if (!out || max_len == 0u || g_win.text_len <= 0) return 0;
    size_t n = (size_t)g_win.text_len < max_len ? (size_t)g_win.text_len : max_len;
    memcpy(out, g_win.text_buf, n);
    g_win.text_len = 0;
    return (int32_t)n;
}
/* @derived FSlateApplication::OnKeyDown */
int32_t ark_win32_poll_events(uint32_t *out, size_t max_len) {
    if (!out || max_len == 0u || g_win.event_len <= 0) return 0;
    size_t n = (size_t)g_win.event_len < max_len ? (size_t)g_win.event_len : max_len;
    memcpy(out, g_win.event_buf, n * sizeof(uint32_t));
    if (n < (size_t)g_win.event_len) memmove(g_win.event_buf, g_win.event_buf + n, ((size_t)g_win.event_len - n) * sizeof(uint32_t));
    g_win.event_len -= (int32_t)n;
    return (int32_t)n;
}
int32_t ark_win32_destroy(void) { if (g_win.hwnd) { DestroyWindow(g_win.hwnd); g_win.hwnd = NULL; } g_win.running = 0; return 0; }
#else
int32_t ark_win32_create(uint32_t w, uint32_t h, const uint8_t *t, size_t tl) { (void)w; (void)h; (void)t; (void)tl; return -99; }
uint64_t ark_win32_hinstance(void) { return 0; }
uint64_t ark_win32_hwnd(void) { return 0; }
int32_t ark_win32_set_cursor_mode(int32_t u) { (void)u; return 0; }
/* @derived FWindowsApplication::ProcessMessage */
int32_t ark_win32_set_chat_mode(int32_t a) { (void)a; return 0; }
/* @derived FWindowsApplication::ProcessMessage */
int32_t ark_win32_poll_text(uint8_t *o, size_t l) { (void)o; (void)l; return 0; }
int32_t ark_win32_poll_events(uint32_t *o, size_t l) { (void)o; (void)l; return 0; }
int32_t ark_win32_poll(uint8_t *o, size_t l) { if (o && l >= 24u) memset(o, 0, l >= 40u ? 40u : 24u); return 0; }
int32_t ark_win32_destroy(void) { return 0; }
#endif
