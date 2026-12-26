// Native Windows OS shim for OpenARK Blood desktop app:
// 1. HTTPS requests & streaming file download via winhttp.dll (Schannel TLS 1.3 + OS cert store).
// 2. Read-only Registry REG_SZ lookup via advapi32.dll (SteamPath / InstallPath).
// 3. Safe URI launch via ShellExecuteW (steam:// and https:// only).
// 4. Atomic file replace via MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) + retry.
// 5. Empty-directory prune via RemoveDirectoryW.
// 6. Win32 Clipboard CF_UNICODETEXT set/get.
// 7. Native folder picker via IFileOpenDialog (FOS_PICKFOLDERS) with SHBrowseForFolderW fallback.
// 8. Current executable path via GetModuleFileNameW.
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif

#include <windows.h>
#include <winhttp.h>
#include <bcrypt.h>
#include <tlhelp32.h>
#include <shellapi.h>
#include <objbase.h>
#include <shobjidl.h>
#include <shlobj.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// A desktop app, not a console program: double-clicking OpenARK.exe must not open a terminal window.
#pragma comment(linker, "/SUBSYSTEM:WINDOWS")
#pragma comment(linker, "/ENTRY:mainCRTStartup")

// Command-line flags (`--version`, `--status`, ...) still print when run from a terminal. Pipes and
// redirects already carry handles; only a bare terminal launch needs the parent's console.
__attribute__((constructor)) static void openark_win_attach_parent_console(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    if (out == NULL || out == INVALID_HANDLE_VALUE) {
        (void)AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

static wchar_t *utf8_to_wide(const uint8_t *s, size_t len) {
    if (s == NULL || len == 0u) {
        wchar_t *empty = (wchar_t *)calloc(1u, sizeof(wchar_t));
        return empty;
    }
    int need = MultiByteToWideChar(CP_UTF8, 0, (const char *)s, (int)len, NULL, 0);
    if (need <= 0) {
        return NULL;
    }
    wchar_t *w = (wchar_t *)calloc((size_t)need + 1u, sizeof(wchar_t));
    if (w == NULL) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, 0, (const char *)s, (int)len, w, need) <= 0) {
        free(w);
        return NULL;
    }
    w[need] = L'\0';
    return w;
}

static int32_t wide_to_utf8_buf(const wchar_t *w, uint8_t *out_ptr, size_t out_cap, uint64_t *out_len) {
    if (w == NULL || out_len == NULL) {
        return -1;
    }
    *out_len = 0u;
    if (w[0] == L'\0') {
        return 0;
    }
    if (out_cap == 0u || out_ptr == NULL) {
        return -4;
    }
    int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, (char *)out_ptr, (int)out_cap, NULL, NULL);
    if (n <= 1) {
        return -4;
    }
    *out_len = (uint64_t)(n - 1);
    return 0;
}

static bool is_allowed_http_url(const URL_COMPONENTS *uc, const wchar_t *host) {
    if (uc->nScheme == INTERNET_SCHEME_HTTPS) {
        return true;
    }
    if (uc->nScheme == INTERNET_SCHEME_HTTP && wcscmp(host, L"127.0.0.1") == 0) {
        return true;
    }
    return false;
}

// Kept for the life of the process so keep-alive connections are reused across requests.
static HINTERNET shared_session(void) {
    static PVOID volatile cached = NULL;
    HINTERNET have = (HINTERNET)InterlockedCompareExchangePointer(&cached, NULL, NULL);
    if (have != NULL) {
        return have;
    }
    HINTERNET made = WinHttpOpen(L"OpenARK-launcher/0.4", WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                                 WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0u);
    if (made == NULL) {
        return NULL;
    }
    have = (HINTERNET)InterlockedCompareExchangePointer(&cached, made, NULL);
    if (have != NULL) {
        WinHttpCloseHandle(made);
        return have;
    }
    return made;
}

// Performs an HTTPS (or loopback http://127.0.0.1) request via Windows winhttp.dll.
// Returns 0 on HTTP exchange completion (*out_status holds HTTP status code, *out_len holds bytes read),
// or negative error code on invalid argument / network failure.
int32_t openark_win_https(
    const uint8_t *method_ptr, size_t method_len,
    const uint8_t *url_ptr, size_t url_len,
    const uint8_t *headers_ptr, size_t headers_len,
    const uint8_t *body_ptr, size_t body_len,
    uint32_t timeout_ms,
    uint8_t *out_ptr, size_t out_cap,
    uint64_t *out_len,
    uint32_t *out_status
) {
    if (out_len == NULL || out_status == NULL || url_ptr == NULL || url_len == 0u ||
        method_ptr == NULL || method_len == 0u || (out_cap > 0u && out_ptr == NULL)) {
        return -1;
    }
    *out_len = 0u;
    *out_status = 0u;

    wchar_t *w_method = utf8_to_wide(method_ptr, method_len);
    wchar_t *w_url = utf8_to_wide(url_ptr, url_len);
    wchar_t *w_headers = (headers_ptr != NULL && headers_len > 0u)
        ? utf8_to_wide(headers_ptr, headers_len)
        : NULL;
    if (w_method == NULL || w_url == NULL || (headers_len > 0u && w_headers == NULL)) {
        free(w_method);
        free(w_url);
        free(w_headers);
        return -2;
    }

    URL_COMPONENTS uc;
    memset(&uc, 0, sizeof(uc));
    uc.dwStructSize = sizeof(uc);
    wchar_t host[256];
    wchar_t path[2048];
    uc.lpszHostName = host;
    uc.dwHostNameLength = 256u;
    uc.lpszUrlPath = path;
    uc.dwUrlPathLength = 2048u;

    int32_t rc = -3;
    HINTERNET h_connect = NULL;
    HINTERNET h_req = NULL;

    if (!WinHttpCrackUrl(w_url, 0u, 0u, &uc)) {
        goto cleanup;
    }
    if (!is_allowed_http_url(&uc, host)) {
        rc = -4;
        goto cleanup;
    }
    bool is_https = (uc.nScheme == INTERNET_SCHEME_HTTPS);

    HINTERNET h_session = shared_session();
    if (h_session == NULL) {
        rc = -5;
        goto cleanup;
    }

    h_connect = WinHttpConnect(h_session, host, uc.nPort, 0u);
    if (h_connect == NULL) {
        rc = -6;
        goto cleanup;
    }

    int t = (timeout_ms == 0u) ? 5000 : (int)timeout_ms;
    DWORD flags = is_https ? WINHTTP_FLAG_SECURE : 0u;
    h_req = WinHttpOpenRequest(
        h_connect,
        w_method,
        (uc.dwUrlPathLength > 0u) ? path : L"/",
        NULL,
        WINHTTP_NO_REFERER,
        WINHTTP_DEFAULT_ACCEPT_TYPES,
        flags
    );
    if (h_req == NULL) {
        rc = -7;
        goto cleanup;
    }

    WinHttpSetTimeouts(h_req, t, t, t, t);

    if (w_headers != NULL && w_headers[0] != L'\0') {
        WinHttpAddRequestHeaders(h_req, w_headers, (DWORD)-1L, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE);
    }

    LPVOID send_body = (body_ptr != NULL && body_len > 0u) ? (LPVOID)body_ptr : WINHTTP_NO_REQUEST_DATA;
    if (!WinHttpSendRequest(h_req, WINHTTP_NO_ADDITIONAL_HEADERS, 0u, send_body, (DWORD)body_len, (DWORD)body_len, 0u)) {
        rc = -8;
        goto cleanup;
    }
    if (!WinHttpReceiveResponse(h_req, NULL)) {
        rc = -9;
        goto cleanup;
    }

    DWORD status = 0u;
    DWORD status_sz = sizeof(status);
    if (!WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_HEADER_NAME_BY_INDEX,
            &status,
            &status_sz,
            WINHTTP_NO_HEADER_INDEX)) {
        rc = -10;
        goto cleanup;
    }
    *out_status = (uint32_t)status;

    size_t total = 0u;
    for (;;) {
        DWORD avail = 0u;
        if (!WinHttpQueryDataAvailable(h_req, &avail)) {
            rc = -11;
            goto cleanup;
        }
        if (avail == 0u) {
            break;
        }
        if (total >= out_cap) {
            break;
        }
        DWORD to_read = avail;
        if ((size_t)to_read > out_cap - total) {
            to_read = (DWORD)(out_cap - total);
        }
        DWORD got = 0u;
        if (!WinHttpReadData(h_req, out_ptr + total, to_read, &got)) {
            rc = -12;
            goto cleanup;
        }
        if (got == 0u) {
            break;
        }
        total += (size_t)got;
    }
    *out_len = (uint64_t)total;
    rc = 0;

cleanup:
    if (h_req != NULL) { WinHttpCloseHandle(h_req); }
    if (h_connect != NULL) { WinHttpCloseHandle(h_connect); }
    free(w_method);
    free(w_url);
    free(w_headers);
    return rc;
}

// Streams an HTTPS (or loopback http://127.0.0.1) asset directly to `dest_path` (e.g. a `.part` temp file)
// in 64 KiB chunks, enforcing `max_bytes`, flushing to disk before close, and reporting bytes written,
// optional Content-Length (`*out_total`), and HTTP status (`*out_status`).
// Returns 0 on HTTP exchange completion (even for non-200 status; file is only written on HTTP 200),
// or negative error code on network/disk/size-limit failure.
int32_t openark_win_download_file(
    const uint8_t *url_ptr, size_t url_len,
    const uint8_t *headers_ptr, size_t headers_len,
    const uint8_t *dest_ptr, size_t dest_len,
    uint32_t timeout_ms,
    uint64_t max_bytes,
    uint64_t *out_bytes,
    uint64_t *out_total,
    uint32_t *out_status
) {
    if (url_ptr == NULL || url_len == 0u || dest_ptr == NULL || dest_len == 0u ||
        out_bytes == NULL || out_total == NULL || out_status == NULL) {
        return -1;
    }
    *out_bytes = 0u;
    *out_total = 0u;
    *out_status = 0u;

    wchar_t *w_url = utf8_to_wide(url_ptr, url_len);
    wchar_t *w_dest = utf8_to_wide(dest_ptr, dest_len);
    wchar_t *w_headers = (headers_ptr != NULL && headers_len > 0u)
        ? utf8_to_wide(headers_ptr, headers_len)
        : NULL;
    if (w_url == NULL || w_dest == NULL || (headers_len > 0u && w_headers == NULL)) {
        free(w_url);
        free(w_dest);
        free(w_headers);
        return -2;
    }

    URL_COMPONENTS uc;
    memset(&uc, 0, sizeof(uc));
    uc.dwStructSize = sizeof(uc);
    wchar_t host[256];
    wchar_t path[2048];
    uc.lpszHostName = host;
    uc.dwHostNameLength = 256u;
    uc.lpszUrlPath = path;
    uc.dwUrlPathLength = 2048u;

    int32_t rc = -3;
    HINTERNET h_session = NULL;
    HINTERNET h_connect = NULL;
    HINTERNET h_req = NULL;
    HANDLE h_file = INVALID_HANDLE_VALUE;
    uint8_t *chunk = NULL;
    bool delete_partial = false;

    if (!WinHttpCrackUrl(w_url, 0u, 0u, &uc)) {
        goto cleanup;
    }
    if (!is_allowed_http_url(&uc, host)) {
        rc = -4;
        goto cleanup;
    }
    bool is_https = (uc.nScheme == INTERNET_SCHEME_HTTPS);

    h_session = WinHttpOpen(
        L"OpenARK-launcher/0.4",
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_NO_PROXY_NAME,
        WINHTTP_NO_PROXY_BYPASS,
        0u
    );
    if (h_session == NULL) {
        rc = -5;
        goto cleanup;
    }

    int t = (timeout_ms == 0u) ? 30000 : (int)timeout_ms;
    WinHttpSetTimeouts(h_session, t, t, t, t);

    h_connect = WinHttpConnect(h_session, host, uc.nPort, 0u);
    if (h_connect == NULL) {
        rc = -6;
        goto cleanup;
    }

    DWORD flags = is_https ? WINHTTP_FLAG_SECURE : 0u;
    h_req = WinHttpOpenRequest(
        h_connect,
        L"GET",
        (uc.dwUrlPathLength > 0u) ? path : L"/",
        NULL,
        WINHTTP_NO_REFERER,
        WINHTTP_DEFAULT_ACCEPT_TYPES,
        flags
    );
    if (h_req == NULL) {
        rc = -7;
        goto cleanup;
    }

    if (w_headers != NULL && w_headers[0] != L'\0') {
        WinHttpAddRequestHeaders(h_req, w_headers, (DWORD)-1L, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE);
    }

    if (!WinHttpSendRequest(h_req, WINHTTP_NO_ADDITIONAL_HEADERS, 0u, WINHTTP_NO_REQUEST_DATA, 0u, 0u, 0u)) {
        rc = -8;
        goto cleanup;
    }
    if (!WinHttpReceiveResponse(h_req, NULL)) {
        rc = -9;
        goto cleanup;
    }

    DWORD status = 0u;
    DWORD status_sz = sizeof(status);
    if (!WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_HEADER_NAME_BY_INDEX,
            &status,
            &status_sz,
            WINHTTP_NO_HEADER_INDEX)) {
        rc = -10;
        goto cleanup;
    }
    *out_status = (uint32_t)status;

    wchar_t cl_buf[64];
    DWORD cl_sz = sizeof(cl_buf);
    if (WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_CONTENT_LENGTH,
            WINHTTP_HEADER_NAME_BY_INDEX,
            cl_buf,
            &cl_sz,
            WINHTTP_NO_HEADER_INDEX)) {
        cl_buf[63] = L'\0';
        *out_total = (uint64_t)_wcstoui64(cl_buf, NULL, 10);
    }

    if (status != 200u) {
        rc = 0;
        goto cleanup;
    }

    uint64_t cap = (max_bytes == 0u) ? (64ull * 1024ull * 1024ull) : max_bytes;
    if (*out_total > 0u && *out_total > cap) {
        rc = -13;
        goto cleanup;
    }

    h_file = CreateFileW(
        w_dest,
        GENERIC_WRITE,
        0u,
        NULL,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        NULL
    );
    if (h_file == INVALID_HANDLE_VALUE) {
        rc = -14;
        goto cleanup;
    }
    delete_partial = true;

    const size_t chunk_cap = 65536u;
    chunk = (uint8_t *)malloc(chunk_cap);
    if (chunk == NULL) {
        rc = -15;
        goto cleanup;
    }

    uint64_t written_total = 0u;
    for (;;) {
        DWORD avail = 0u;
        if (!WinHttpQueryDataAvailable(h_req, &avail)) {
            rc = -11;
            goto cleanup;
        }
        if (avail == 0u) {
            break;
        }
        DWORD to_read = (avail > (DWORD)chunk_cap) ? (DWORD)chunk_cap : avail;
        DWORD got = 0u;
        if (!WinHttpReadData(h_req, chunk, to_read, &got)) {
            rc = -12;
            goto cleanup;
        }
        if (got == 0u) {
            break;
        }
        if (written_total + (uint64_t)got > cap) {
            rc = -13;
            goto cleanup;
        }
        DWORD written = 0u;
        if (!WriteFile(h_file, chunk, got, &written, NULL) || written != got) {
            rc = -16;
            goto cleanup;
        }
        written_total += (uint64_t)written;
    }

    FlushFileBuffers(h_file);
    CloseHandle(h_file);
    h_file = INVALID_HANDLE_VALUE;
    delete_partial = false;
    *out_bytes = written_total;
    rc = 0;

cleanup:
    free(chunk);
    if (h_file != INVALID_HANDLE_VALUE) {
        CloseHandle(h_file);
    }
    if (delete_partial && w_dest != NULL) {
        DeleteFileW(w_dest);
    }
    if (h_req != NULL) { WinHttpCloseHandle(h_req); }
    if (h_connect != NULL) { WinHttpCloseHandle(h_connect); }
    if (h_session != NULL) { WinHttpCloseHandle(h_session); }
    free(w_url);
    free(w_dest);
    free(w_headers);
    return rc;
}

// Read-only Windows Registry REG_SZ lookup.
// hive: 0 = HKEY_CURRENT_USER, 1 = HKEY_LOCAL_MACHINE.
int32_t openark_win_reg_sz(
    uint32_t hive,
    const uint8_t *subkey_ptr, size_t subkey_len,
    const uint8_t *value_ptr, size_t value_len,
    uint8_t *out_ptr, size_t out_cap,
    uint64_t *out_len
) {
    if (out_len == NULL || subkey_ptr == NULL || value_ptr == NULL || (out_cap > 0u && out_ptr == NULL)) {
        return -1;
    }
    *out_len = 0u;
    HKEY root = (hive == 0u) ? HKEY_CURRENT_USER : HKEY_LOCAL_MACHINE;
    wchar_t *w_sub = utf8_to_wide(subkey_ptr, subkey_len);
    wchar_t *w_val = utf8_to_wide(value_ptr, value_len);
    if (w_sub == NULL || w_val == NULL) {
        free(w_sub);
        free(w_val);
        return -2;
    }

    wchar_t wbuf[1024];
    DWORD cb = (DWORD)sizeof(wbuf);
    LSTATUS st = RegGetValueW(root, w_sub, w_val, RRF_RT_REG_SZ, NULL, wbuf, &cb);
    free(w_sub);
    free(w_val);
    if (st != ERROR_SUCCESS || cb < sizeof(wchar_t)) {
        return -3;
    }
    wbuf[1023] = L'\0';
    return wide_to_utf8_buf(wbuf, out_ptr, out_cap, out_len);
}

// Opens a validated `steam://` or `https://` URI via Win32 ShellExecuteW.
// Rejects arbitrary executables, file paths, and shell metacharacters.
int32_t openark_win_shell_open(const uint8_t *uri_ptr, size_t uri_len) {
    if (uri_ptr == NULL || uri_len < 8u) {
        return -1;
    }
    bool ok_scheme =
        (uri_len >= 8u && memcmp(uri_ptr, "steam://", 8u) == 0) ||
        (uri_len >= 8u && memcmp(uri_ptr, "https://", 8u) == 0);
    // Also permit opening a local rendered .png image (e.g. Mod Studio world slice), never executables/scripts.
    bool ok_png = false;
    if (!ok_scheme && uri_len >= 5u &&
        (uri_ptr[uri_len - 4u] == '.') &&
        (uri_ptr[uri_len - 3u] == 'p' || uri_ptr[uri_len - 3u] == 'P') &&
        (uri_ptr[uri_len - 2u] == 'n' || uri_ptr[uri_len - 2u] == 'N') &&
        (uri_ptr[uri_len - 1u] == 'g' || uri_ptr[uri_len - 1u] == 'G')) {
        ok_png = true;
    }
    if (!ok_scheme && !ok_png) {
        return -2;
    }
    for (size_t i = 0u; i < uri_len; ++i) {
        uint8_t c = uri_ptr[i];
        if (c < 32u || c == 127u) {
            return -3;
        }
    }
    wchar_t *w_uri = utf8_to_wide(uri_ptr, uri_len);
    if (w_uri == NULL) {
        return -4;
    }
    HINSTANCE res = ShellExecuteW(NULL, L"open", w_uri, NULL, NULL, SW_SHOWNORMAL);
    free(w_uri);
    return ((INT_PTR)res > 32) ? 0 : -5;
}

// Atomic file replace using MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
// with bounded retry on transient Windows sharing violations.
int32_t openark_win_move_replace(
    const uint8_t *src_ptr, size_t src_len,
    const uint8_t *dst_ptr, size_t dst_len
) {
    if (src_ptr == NULL || src_len == 0u || dst_ptr == NULL || dst_len == 0u) {
        return -1;
    }
    wchar_t *w_src = utf8_to_wide(src_ptr, src_len);
    wchar_t *w_dst = utf8_to_wide(dst_ptr, dst_len);
    if (w_src == NULL || w_dst == NULL) {
        free(w_src);
        free(w_dst);
        return -2;
    }
    int32_t rc = -3;
    DWORD backoff = 40u;
    for (int attempt = 0; attempt < 5; ++attempt) {
        if (MoveFileExW(w_src, w_dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
            rc = 0;
            break;
        }
        DWORD err = GetLastError();
        if (attempt < 4 && (err == ERROR_SHARING_VIOLATION || err == ERROR_ACCESS_DENIED || err == ERROR_LOCK_VIOLATION)) {
            Sleep(backoff);
            backoff *= 2u;
        } else {
            rc = -(int32_t)(err & 0x7FFF);
            if (rc == 0) { rc = -3; }
            break;
        }
    }
    free(w_src);
    free(w_dst);
    return rc;
}

// Removes a strictly empty directory via RemoveDirectoryW (never deletes non-empty dirs).
int32_t openark_win_remove_empty_dir(const uint8_t *path_ptr, size_t path_len) {
    if (path_ptr == NULL || path_len == 0u) {
        return -1;
    }
    wchar_t *w_path = utf8_to_wide(path_ptr, path_len);
    if (w_path == NULL) {
        return -2;
    }
    BOOL ok = RemoveDirectoryW(w_path);
    free(w_path);
    return ok ? 0 : -3;
}

// Writes UTF-8 text to the Win32 clipboard as CF_UNICODETEXT.
int32_t openark_win_clipboard_set_text(const uint8_t *text_ptr, size_t text_len) {
    if (text_len > 0u && text_ptr == NULL) {
        return -1;
    }
    wchar_t *w_text = utf8_to_wide(text_ptr, text_len);
    if (w_text == NULL) {
        return -2;
    }
    size_t wlen = wcslen(w_text);
    size_t bytes = (wlen + 1u) * sizeof(wchar_t);

    HGLOBAL hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if (hmem == NULL) {
        free(w_text);
        return -3;
    }
    void *dst = GlobalLock(hmem);
    if (dst == NULL) {
        GlobalFree(hmem);
        free(w_text);
        return -4;
    }
    memcpy(dst, w_text, bytes);
    GlobalUnlock(hmem);
    free(w_text);

    bool opened = false;
    for (int i = 0; i < 4; ++i) {
        if (OpenClipboard(NULL)) {
            opened = true;
            break;
        }
        Sleep(15u);
    }
    if (!opened) {
        GlobalFree(hmem);
        return -5;
    }
    if (!EmptyClipboard()) {
        CloseClipboard();
        GlobalFree(hmem);
        return -6;
    }
    if (SetClipboardData(CF_UNICODETEXT, hmem) == NULL) {
        CloseClipboard();
        GlobalFree(hmem);
        return -7;
    }
    CloseClipboard();
    return 0;
}

// Reads CF_UNICODETEXT from the Win32 clipboard into a UTF-8 buffer.
int32_t openark_win_clipboard_get_text(uint8_t *out_ptr, size_t out_cap, uint64_t *out_len) {
    if (out_len == NULL || (out_cap > 0u && out_ptr == NULL)) {
        return -1;
    }
    *out_len = 0u;
    if (!IsClipboardFormatAvailable(CF_UNICODETEXT)) {
        return 1;
    }
    if (!OpenClipboard(NULL)) {
        return -2;
    }
    HANDLE hdata = GetClipboardData(CF_UNICODETEXT);
    if (hdata == NULL) {
        CloseClipboard();
        return -3;
    }
    const wchar_t *w = (const wchar_t *)GlobalLock(hdata);
    if (w == NULL) {
        CloseClipboard();
        return -4;
    }
    int32_t rc = wide_to_utf8_buf(w, out_ptr, out_cap, out_len);
    GlobalUnlock(hdata);
    CloseClipboard();
    return rc;
}

// Native Windows folder picker using IFileOpenDialog (FOS_PICKFOLDERS), falling back to SHBrowseForFolderW.
// Returns 0 on selection (*out_len > 0), 1 on cancel, negative on error.
int32_t openark_win_pick_folder(
    const uint8_t *title_ptr, size_t title_len,
    const uint8_t *initial_ptr, size_t initial_len,
    uint8_t *out_ptr, size_t out_cap,
    uint64_t *out_len
) {
    if (out_len == NULL || out_ptr == NULL || out_cap == 0u) {
        return -1;
    }
    *out_len = 0u;

    wchar_t *w_title = (title_ptr != NULL && title_len > 0u)
        ? utf8_to_wide(title_ptr, title_len)
        : utf8_to_wide((const uint8_t *)"Select ARK folder", 17u);
    wchar_t *w_init = (initial_ptr != NULL && initial_len > 0u)
        ? utf8_to_wide(initial_ptr, initial_len)
        : NULL;

    HRESULT hr_com = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    bool com_uninit = SUCCEEDED(hr_com);

    IFileOpenDialog *pfd = NULL;
    HRESULT hr = CoCreateInstance(
        &CLSID_FileOpenDialog,
        NULL,
        CLSCTX_INPROC_SERVER,
        &IID_IFileOpenDialog,
        (void **)&pfd
    );
    if (SUCCEEDED(hr) && pfd != NULL) {
        DWORD opts = 0u;
        if (SUCCEEDED(pfd->lpVtbl->GetOptions(pfd, &opts))) {
            pfd->lpVtbl->SetOptions(pfd, opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        }
        if (w_title != NULL) {
            pfd->lpVtbl->SetTitle(pfd, w_title);
        }
        if (w_init != NULL && w_init[0] != L'\0') {
            IShellItem *init_item = NULL;
            if (SUCCEEDED(SHCreateItemFromParsingName(w_init, NULL, &IID_IShellItem, (void **)&init_item)) && init_item != NULL) {
                pfd->lpVtbl->SetFolder(pfd, init_item);
                init_item->lpVtbl->Release(init_item);
            }
        }
        HRESULT show_hr = pfd->lpVtbl->Show(pfd, NULL);
        int32_t rc = 1;
        if (SUCCEEDED(show_hr)) {
            IShellItem *item = NULL;
            if (SUCCEEDED(pfd->lpVtbl->GetResult(pfd, &item)) && item != NULL) {
                PWSTR psz = NULL;
                if (SUCCEEDED(item->lpVtbl->GetDisplayName(item, SIGDN_FILESYSPATH, &psz)) && psz != NULL) {
                    rc = wide_to_utf8_buf(psz, out_ptr, out_cap, out_len);
                    CoTaskMemFree(psz);
                } else {
                    rc = -3;
                }
                item->lpVtbl->Release(item);
            } else {
                rc = -2;
            }
        } else if (show_hr == HRESULT_FROM_WIN32(ERROR_CANCELLED)) {
            rc = 1;
        } else {
            rc = -4;
        }
        pfd->lpVtbl->Release(pfd);
        if (com_uninit) { CoUninitialize(); }
        free(w_title);
        free(w_init);
        return rc;
    }

    // Fallback: SHBrowseForFolderW
    BROWSEINFOW bi;
    memset(&bi, 0, sizeof(bi));
    bi.lpszTitle = (w_title != NULL) ? w_title : L"Select ARK folder";
    bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
    PIDLIST_ABSOLUTE pidl = SHBrowseForFolderW(&bi);
    int32_t rc = 1;
    if (pidl != NULL) {
        wchar_t path_buf[MAX_PATH];
        if (SHGetPathFromIDListW(pidl, path_buf)) {
            rc = wide_to_utf8_buf(path_buf, out_ptr, out_cap, out_len);
        } else {
            rc = -5;
        }
        CoTaskMemFree(pidl);
    }
    if (com_uninit) { CoUninitialize(); }
    free(w_title);
    free(w_init);
    return rc;
}

// Returns the current executable's full UTF-8 path via GetModuleFileNameW.
int32_t openark_win_current_exe(uint8_t *out_ptr, size_t out_cap, uint64_t *out_len) {
    if (out_len == NULL || out_ptr == NULL || out_cap == 0u) {
        return -1;
    }
    *out_len = 0u;
    wchar_t wbuf[2048];
    DWORD n = GetModuleFileNameW(NULL, wbuf, 2048u);
    if (n == 0u || n >= 2048u) {
        return -2;
    }
    wbuf[n] = L'\0';
    return wide_to_utf8_buf(wbuf, out_ptr, out_cap, out_len);
}

// Safely launches an executable directly via CreateProcessW (NEVER invokes cmd.exe or a shell).
// `flags`: bit 0 = CREATE_NO_WINDOW.
// Returns 0 on success (*out_pid receives dwProcessId), negative on validation/spawn error.
int32_t openark_win_spawn_process(
    const uint8_t *exe_ptr, size_t exe_len,
    const uint8_t *cmdline_ptr, size_t cmdline_len,
    const uint8_t *cwd_ptr, size_t cwd_len,
    uint32_t flags,
    uint32_t *out_pid
) {
    if (out_pid == NULL || exe_ptr == NULL || exe_len == 0u || cmdline_ptr == NULL || cmdline_len == 0u) {
        return -1;
    }
    *out_pid = 0u;
    for (size_t i = 0u; i < exe_len; ++i) {
        uint8_t c = exe_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }
    for (size_t i = 0u; i < cmdline_len; ++i) {
        uint8_t c = cmdline_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }
    wchar_t *w_exe = utf8_to_wide(exe_ptr, exe_len);
    wchar_t *w_cmd = utf8_to_wide(cmdline_ptr, cmdline_len);
    wchar_t *w_cwd = (cwd_ptr != NULL && cwd_len > 0u) ? utf8_to_wide(cwd_ptr, cwd_len) : NULL;
    if (w_exe == NULL || w_cmd == NULL || (cwd_len > 0u && w_cwd == NULL)) {
        free(w_exe);
        free(w_cmd);
        free(w_cwd);
        return -3;
    }

    STARTUPINFOW si;
    memset(&si, 0, sizeof(si));
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi;
    memset(&pi, 0, sizeof(pi));

    DWORD creation_flags = CREATE_NEW_PROCESS_GROUP;
    if ((flags & 1u) != 0u) {
        creation_flags |= CREATE_NO_WINDOW;
    }

    BOOL ok = CreateProcessW(
        w_exe,
        w_cmd,
        NULL,
        NULL,
        FALSE,
        creation_flags,
        NULL,
        (w_cwd != NULL && w_cwd[0] != L'\0') ? w_cwd : NULL,
        &si,
        &pi
    );
    int32_t rc = 0;
    if (!ok) {
        DWORD err = GetLastError();
        rc = -(int32_t)(err & 0x7FFF);
        if (rc == 0) { rc = -4; }
    } else {
        *out_pid = (uint32_t)pi.dwProcessId;
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }

    free(w_exe);
    free(w_cmd);
    free(w_cwd);
    return rc;
}

// Checks whether a process PID is currently alive (1 = running, 0 = exited/not found).
int32_t openark_win_process_alive(uint32_t pid) {
    if (pid == 0u) {
        return 0;
    }
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, (DWORD)pid);
    if (h == NULL) {
        return 0;
    }
    DWORD code = 0u;
    BOOL ok = GetExitCodeProcess(h, &code);
    CloseHandle(h);
    return (ok && code == STILL_ACTIVE) ? 1 : 0;
}

// Terminates a locally spawned process by PID (0 on success, negative on error).
int32_t openark_win_terminate_process(uint32_t pid) {
    if (pid == 0u) {
        return -1;
    }
    HANDLE h = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, FALSE, (DWORD)pid);
    if (h == NULL) {
        return -2;
    }
    BOOL ok = TerminateProcess(h, 0u);
    if (ok) {
        WaitForSingleObject(h, 2000u);
    }
    CloseHandle(h);
    return ok ? 0 : -3;
}

// Guarded anonymous pipe reader + kill-on-close Job Object for locally spawned Blood ARK Server.
// Assigning the child server to a JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE Job guarantees zero orphan
// blood-ark-server.exe processes even if OpenARK.exe exits unexpectedly or is force-closed.
static INIT_ONCE g_host_pipe_once = INIT_ONCE_STATIC_INIT;
static CRITICAL_SECTION g_host_pipe_lock;
static HANDLE g_host_pipe_read = NULL;
static HANDLE g_host_job = NULL;

static BOOL CALLBACK init_host_pipe_lock(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    InitializeCriticalSection(&g_host_pipe_lock);
    HANDLE job = CreateJobObjectW(NULL, NULL);
    if (job != NULL) {
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION jeli;
        memset(&jeli, 0, sizeof(jeli));
        jeli.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if (SetInformationJobObject(job, JobObjectExtendedLimitInformation, &jeli, sizeof(jeli))) {
            g_host_job = job;
        } else {
            CloseHandle(job);
        }
    }
    return TRUE;
}

static void host_job_assign_locked(HANDLE h_process) {
    InitOnceExecuteOnce(&g_host_pipe_once, init_host_pipe_lock, NULL, NULL);
    EnterCriticalSection(&g_host_pipe_lock);
    if (g_host_job != NULL && h_process != NULL) {
        (void)AssignProcessToJobObject(g_host_job, h_process);
    }
    LeaveCriticalSection(&g_host_pipe_lock);
}

static void host_pipe_set_locked(HANDLE new_read) {
    InitOnceExecuteOnce(&g_host_pipe_once, init_host_pipe_lock, NULL, NULL);
    EnterCriticalSection(&g_host_pipe_lock);
    if (g_host_pipe_read != NULL) {
        CloseHandle(g_host_pipe_read);
    }
    g_host_pipe_read = new_read;
    LeaveCriticalSection(&g_host_pipe_lock);
}

// Spawns an executable directly via CreateProcessW (NEVER invokes cmd.exe) with combined stdout+stderr
// redirected to a 64 KiB anonymous pipe readable via `openark_win_poll_process_output`.
int32_t openark_win_spawn_process_captured(
    const uint8_t *exe_ptr, size_t exe_len,
    const uint8_t *cmdline_ptr, size_t cmdline_len,
    const uint8_t *cwd_ptr, size_t cwd_len,
    uint32_t flags,
    uint32_t *out_pid
) {
    if (out_pid == NULL || exe_ptr == NULL || exe_len == 0u || cmdline_ptr == NULL || cmdline_len == 0u) {
        return -1;
    }
    *out_pid = 0u;
    for (size_t i = 0u; i < exe_len; ++i) {
        uint8_t c = exe_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }
    for (size_t i = 0u; i < cmdline_len; ++i) {
        uint8_t c = cmdline_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }
    wchar_t *w_exe = utf8_to_wide(exe_ptr, exe_len);
    wchar_t *w_cmd = utf8_to_wide(cmdline_ptr, cmdline_len);
    wchar_t *w_cwd = (cwd_ptr != NULL && cwd_len > 0u) ? utf8_to_wide(cwd_ptr, cwd_len) : NULL;
    if (w_exe == NULL || w_cmd == NULL || (cwd_len > 0u && w_cwd == NULL)) {
        free(w_exe);
        free(w_cmd);
        free(w_cwd);
        return -3;
    }

    SECURITY_ATTRIBUTES sa;
    memset(&sa, 0, sizeof(sa));
    sa.nLength = sizeof(sa);
    sa.bInheritHandle = TRUE;

    HANDLE h_read = NULL;
    HANDLE h_write = NULL;
    if (!CreatePipe(&h_read, &h_write, &sa, 65536u)) {
        free(w_exe);
        free(w_cmd);
        free(w_cwd);
        return -5;
    }
    SetHandleInformation(h_read, HANDLE_FLAG_INHERIT, 0u);

    HANDLE h_nul = CreateFileW(
        L"NUL",
        GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        &sa,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        NULL
    );

    STARTUPINFOW si;
    memset(&si, 0, sizeof(si));
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = (h_nul != INVALID_HANDLE_VALUE) ? h_nul : NULL;
    si.hStdOutput = h_write;
    si.hStdError = h_write;

    PROCESS_INFORMATION pi;
    memset(&pi, 0, sizeof(pi));

    DWORD creation_flags = CREATE_NEW_PROCESS_GROUP;
    if ((flags & 1u) != 0u) {
        creation_flags |= CREATE_NO_WINDOW;
    }

    BOOL ok = CreateProcessW(
        w_exe,
        w_cmd,
        NULL,
        NULL,
        TRUE,
        creation_flags,
        NULL,
        (w_cwd != NULL && w_cwd[0] != L'\0') ? w_cwd : NULL,
        &si,
        &pi
    );

    CloseHandle(h_write);
    if (h_nul != INVALID_HANDLE_VALUE) {
        CloseHandle(h_nul);
    }

    int32_t rc = 0;
    if (!ok) {
        DWORD err = GetLastError();
        CloseHandle(h_read);
        rc = -(int32_t)(err & 0x7FFF);
        if (rc == 0) { rc = -4; }
    } else {
        *out_pid = (uint32_t)pi.dwProcessId;
        host_job_assign_locked(pi.hProcess);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        host_pipe_set_locked(h_read);
    }

    free(w_exe);
    free(w_cmd);
    free(w_cwd);
    return rc;
}

// Non-blocking drain of captured stdout/stderr from the spawned local server process.
// Returns 0 if pipe is active (*out_len may be 0 when idle), 1 on EOF/no active pipe, negative on error.
int32_t openark_win_poll_process_output(uint8_t *out_ptr, size_t out_cap, uint64_t *out_len) {
    if (out_len == NULL || (out_cap > 0u && out_ptr == NULL)) {
        return -1;
    }
    *out_len = 0u;
    InitOnceExecuteOnce(&g_host_pipe_once, init_host_pipe_lock, NULL, NULL);
    EnterCriticalSection(&g_host_pipe_lock);
    HANDLE h = g_host_pipe_read;
    if (h == NULL) {
        LeaveCriticalSection(&g_host_pipe_lock);
        return 1;
    }
    DWORD avail = 0u;
    if (!PeekNamedPipe(h, NULL, 0u, NULL, &avail, NULL)) {
        DWORD err = GetLastError();
        if (err == ERROR_BROKEN_PIPE || err == ERROR_PIPE_NOT_CONNECTED) {
            CloseHandle(g_host_pipe_read);
            g_host_pipe_read = NULL;
            LeaveCriticalSection(&g_host_pipe_lock);
            return 1;
        }
        LeaveCriticalSection(&g_host_pipe_lock);
        return -2;
    }
    if (avail == 0u || out_cap == 0u) {
        LeaveCriticalSection(&g_host_pipe_lock);
        return 0;
    }
    DWORD to_read = (avail > (DWORD)out_cap) ? (DWORD)out_cap : avail;
    DWORD got = 0u;
    BOOL ok = ReadFile(h, out_ptr, to_read, &got, NULL);
    if (!ok) {
        DWORD err = GetLastError();
        if (err == ERROR_BROKEN_PIPE) {
            CloseHandle(g_host_pipe_read);
            g_host_pipe_read = NULL;
            LeaveCriticalSection(&g_host_pipe_lock);
            return 1;
        }
        LeaveCriticalSection(&g_host_pipe_lock);
        return -3;
    }
    *out_len = (uint64_t)got;
    LeaveCriticalSection(&g_host_pipe_lock);
    return 0;
}

// Closes the captured local server output pipe cleanly (idempotent).
int32_t openark_win_close_process_output(void) {
    host_pipe_set_locked(NULL);
    return 0;
}

// Runs an executable directly via CreateProcessW (NEVER invokes cmd.exe or a shell)
// with CREATE_NO_WINDOW, capturing stdout up to `out_cap` bytes while draining any
// excess bytes so the child never blocks on a full pipe, redirecting stdin/stderr to NUL,
// and enforcing `timeout_ms` (terminating the child cleanly on timeout).
// Returns 0 on completion (*out_len, *out_exit_code set), -6 on timeout, or negative error code.
int32_t openark_win_run_capture(
    const uint8_t *exe_ptr, size_t exe_len,
    const uint8_t *cmdline_ptr, size_t cmdline_len,
    const uint8_t *cwd_ptr, size_t cwd_len,
    uint32_t timeout_ms,
    uint8_t *out_ptr, size_t out_cap,
    uint64_t *out_len,
    int32_t *out_exit_code
) {
    if (out_len == NULL || out_exit_code == NULL || exe_ptr == NULL || exe_len == 0u ||
        cmdline_ptr == NULL || cmdline_len == 0u || (out_cap > 0u && out_ptr == NULL)) {
        return -1;
    }
    *out_len = 0u;
    *out_exit_code = -1;

    for (size_t i = 0u; i < exe_len; ++i) {
        uint8_t c = exe_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }
    for (size_t i = 0u; i < cmdline_len; ++i) {
        uint8_t c = cmdline_ptr[i];
        if (c < 32u || c == 127u) {
            return -2;
        }
    }

    wchar_t *w_exe = utf8_to_wide(exe_ptr, exe_len);
    wchar_t *w_cmd = utf8_to_wide(cmdline_ptr, cmdline_len);
    wchar_t *w_cwd = (cwd_ptr != NULL && cwd_len > 0u) ? utf8_to_wide(cwd_ptr, cwd_len) : NULL;
    if (w_exe == NULL || w_cmd == NULL || (cwd_len > 0u && w_cwd == NULL)) {
        free(w_exe);
        free(w_cmd);
        free(w_cwd);
        return -3;
    }

    SECURITY_ATTRIBUTES sa;
    memset(&sa, 0, sizeof(sa));
    sa.nLength = sizeof(sa);
    sa.bInheritHandle = TRUE;

    HANDLE h_read = NULL;
    HANDLE h_write = NULL;
    if (!CreatePipe(&h_read, &h_write, &sa, 65536u)) {
        free(w_exe);
        free(w_cmd);
        free(w_cwd);
        return -5;
    }
    SetHandleInformation(h_read, HANDLE_FLAG_INHERIT, 0u);

    HANDLE h_nul_in = CreateFileW(
        L"NUL", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
        &sa, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL
    );
    HANDLE h_nul_err = CreateFileW(
        L"NUL", GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
        &sa, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL
    );

    STARTUPINFOW si;
    memset(&si, 0, sizeof(si));
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = (h_nul_in != INVALID_HANDLE_VALUE) ? h_nul_in : NULL;
    si.hStdOutput = h_write;
    si.hStdError = (h_nul_err != INVALID_HANDLE_VALUE) ? h_nul_err : h_write;

    PROCESS_INFORMATION pi;
    memset(&pi, 0, sizeof(pi));

    BOOL ok = CreateProcessW(
        w_exe,
        w_cmd,
        NULL,
        NULL,
        TRUE,
        CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
        NULL,
        (w_cwd != NULL && w_cwd[0] != L'\0') ? w_cwd : NULL,
        &si,
        &pi
    );

    CloseHandle(h_write);
    if (h_nul_in != INVALID_HANDLE_VALUE) { CloseHandle(h_nul_in); }
    if (h_nul_err != INVALID_HANDLE_VALUE) { CloseHandle(h_nul_err); }
    free(w_exe);
    free(w_cmd);
    free(w_cwd);

    if (!ok) {
        DWORD err = GetLastError();
        CloseHandle(h_read);
        int32_t rc = -(int32_t)(err & 0x7FFF);
        return (rc == 0) ? -4 : rc;
    }

    CloseHandle(pi.hThread);

    uint64_t limit_ms = (timeout_ms == 0u) ? 60000ull : (uint64_t)timeout_ms;
    ULONGLONG start_ms = GetTickCount64();
    size_t total = 0u;
    uint8_t discard[4096];
    int32_t rc = 0;

    for (;;) {
        DWORD avail = 0u;
        if (!PeekNamedPipe(h_read, NULL, 0u, NULL, &avail, NULL)) {
            break;
        }
        if (avail > 0u) {
            DWORD got = 0u;
            if (total < out_cap) {
                size_t rem = out_cap - total;
                DWORD to_read = (avail > (DWORD)rem) ? (DWORD)rem : avail;
                if (!ReadFile(h_read, out_ptr + total, to_read, &got, NULL) || got == 0u) {
                    break;
                }
                total += (size_t)got;
            } else {
                DWORD to_read = (avail > (DWORD)sizeof(discard)) ? (DWORD)sizeof(discard) : avail;
                if (!ReadFile(h_read, discard, to_read, &got, NULL) || got == 0u) {
                    break;
                }
            }
            continue;
        }

        DWORD wait_res = WaitForSingleObject(pi.hProcess, 15u);
        if (wait_res == WAIT_OBJECT_0) {
            // Drain any remaining buffered stdout bytes after process exit
            for (;;) {
                DWORD post_avail = 0u;
                if (!PeekNamedPipe(h_read, NULL, 0u, NULL, &post_avail, NULL) || post_avail == 0u) {
                    break;
                }
                DWORD got = 0u;
                if (total < out_cap) {
                    size_t rem = out_cap - total;
                    DWORD to_read = (post_avail > (DWORD)rem) ? (DWORD)rem : post_avail;
                    if (!ReadFile(h_read, out_ptr + total, to_read, &got, NULL) || got == 0u) {
                        break;
                    }
                    total += (size_t)got;
                } else {
                    DWORD to_read = (post_avail > (DWORD)sizeof(discard)) ? (DWORD)sizeof(discard) : post_avail;
                    if (!ReadFile(h_read, discard, to_read, &got, NULL) || got == 0u) {
                        break;
                    }
                }
            }
            break;
        }

        if ((uint64_t)(GetTickCount64() - start_ms) >= limit_ms) {
            TerminateProcess(pi.hProcess, 1u);
            WaitForSingleObject(pi.hProcess, 2000u);
            rc = -6;
            break;
        }
    }

    if (rc == 0) {
        WaitForSingleObject(pi.hProcess, 2000u);
        DWORD exit_code = 0u;
        if (GetExitCodeProcess(pi.hProcess, &exit_code)) {
            *out_exit_code = (int32_t)exit_code;
        }
    }

    CloseHandle(h_read);
    CloseHandle(pi.hProcess);
    *out_len = (uint64_t)total;
    return rc;
}

// 1 when a process with this image name is running, 0 when not, negative on failure.
int32_t openark_win_process_running(const uint8_t *name_ptr, size_t name_len) {
    wchar_t *name = utf8_to_wide(name_ptr, name_len);
    if (name == NULL) {
        return -1;
    }
    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0u);
    if (snap == INVALID_HANDLE_VALUE) {
        free(name);
        return -2;
    }
    PROCESSENTRY32W entry;
    memset(&entry, 0, sizeof(entry));
    entry.dwSize = sizeof(entry);
    int32_t found = 0;
    for (BOOL ok = Process32FirstW(snap, &entry); ok; ok = Process32NextW(snap, &entry)) {
        if (_wcsicmp(entry.szExeFile, name) == 0) {
            found = 1;
            break;
        }
    }
    CloseHandle(snap);
    free(name);
    return found;
}

// AES-256 decryption for Steam depot data: CBC with PKCS7 when `iv_len` is 16, one raw ECB
// block when `iv_len` is 0. Returns 0 and the plaintext length in *out_len, or a negative code.
int32_t openark_win_aes256_decrypt(
    const uint8_t *key_ptr, size_t key_len,
    const uint8_t *iv_ptr, size_t iv_len,
    const uint8_t *data_ptr, size_t data_len,
    uint8_t *out_ptr, size_t out_cap,
    uint64_t *out_len
) {
    if (key_ptr == NULL || key_len != 32u || data_ptr == NULL || out_ptr == NULL || out_len == NULL ||
        data_len == 0u || data_len % 16u != 0u || out_cap < data_len || data_len > 0x7fffffffu ||
        (iv_len != 0u && iv_len != 16u) || (iv_len == 0u && data_len != 16u)) {
        return -1;
    }
    *out_len = 0u;
    BCRYPT_ALG_HANDLE alg = NULL;
    BCRYPT_KEY_HANDLE key = NULL;
    int32_t rc = -2;
    if (BCryptOpenAlgorithmProvider(&alg, BCRYPT_AES_ALGORITHM, NULL, 0u) < 0) {
        return rc;
    }
    PWSTR mode = (iv_len == 0u) ? BCRYPT_CHAIN_MODE_ECB : BCRYPT_CHAIN_MODE_CBC;
    ULONG mode_bytes = (ULONG)((wcslen(mode) + 1u) * sizeof(wchar_t));
    if (BCryptSetProperty(alg, BCRYPT_CHAINING_MODE, (PUCHAR)mode, mode_bytes, 0u) < 0 ||
        BCryptGenerateSymmetricKey(alg, &key, NULL, 0u, (PUCHAR)key_ptr, 32u, 0u) < 0) {
        goto done;
    }
    uint8_t iv[16];
    if (iv_len == 16u) {
        memcpy(iv, iv_ptr, 16u);
    }
    ULONG got = 0u;
    if (BCryptDecrypt(key, (PUCHAR)data_ptr, (ULONG)data_len, NULL, (iv_len == 16u) ? iv : NULL,
                      (ULONG)iv_len, out_ptr, (ULONG)out_cap, &got,
                      (iv_len == 16u) ? BCRYPT_BLOCK_PADDING : 0u) < 0) {
        rc = -3;
        goto done;
    }
    *out_len = (uint64_t)got;
    rc = 0;
done:
    if (key != NULL) { BCryptDestroyKey(key); }
    BCryptCloseAlgorithmProvider(alg, 0u);
    return rc;
}
