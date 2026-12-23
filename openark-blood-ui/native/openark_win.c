// Native Windows OS shim for OpenARK Blood desktop app (~150 LOC):
// 1. HTTPS requests via winhttp.dll (Schannel TLS 1.3 + OS certificate store).
// 2. Read-only Registry REG_SZ lookup via advapi32.dll (SteamPath / InstallPath).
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
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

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

// Performs an HTTPS (or loopback http://127.0.0.1) request via Windows winhttp.dll.
// Returns 0 on HTTP exchange completion (*out_status holds HTTP status code, *out_len holds bytes read),
// or negative error code on invalid argument / network failure / overflow.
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
    HINTERNET h_session = NULL;
    HINTERNET h_connect = NULL;
    HINTERNET h_req = NULL;

    if (!WinHttpCrackUrl(w_url, 0u, 0u, &uc)) {
        goto cleanup;
    }
    bool is_https = (uc.nScheme == INTERNET_SCHEME_HTTPS);
    bool is_loopback_http = (uc.nScheme == INTERNET_SCHEME_HTTP) && (wcscmp(host, L"127.0.0.1") == 0);
    if (!is_https && !is_loopback_http) {
        rc = -4;
        goto cleanup;
    }

    h_session = WinHttpOpen(
        L"OpenARK-launcher/0.2",
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_NO_PROXY_NAME,
        WINHTTP_NO_PROXY_BYPASS,
        0u
    );
    if (h_session == NULL) {
        rc = -5;
        goto cleanup;
    }

    int t = (timeout_ms == 0u) ? 5000 : (int)timeout_ms;
    WinHttpSetTimeouts(h_session, t, t, t, t);

    h_connect = WinHttpConnect(h_session, host, uc.nPort, 0u);
    if (h_connect == NULL) {
        rc = -6;
        goto cleanup;
    }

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
            // Stop cleanly at caller cap without failing status inspection.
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
    if (h_session != NULL) { WinHttpCloseHandle(h_session); }
    free(w_method);
    free(w_url);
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
    int n = WideCharToMultiByte(CP_UTF8, 0, wbuf, -1, (char *)out_ptr, (int)out_cap, NULL, NULL);
    if (n <= 1) {
        return -4;
    }
    *out_len = (uint64_t)(n - 1);
    return 0;
}
