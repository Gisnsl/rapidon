/* c_smoke.c — pure-C smoke test of the librapidon ABI (rapidon.h).
 * Proves the header compiles as C11 and the basic ownership/error
 * contract works without any C++ or Python. argv[1] = test-server
 * base URL (default http://127.0.0.1:8931). Exit 0 = pass. */
#include <stdio.h>
#include <string.h>

#include "rapidon.h"

static int failures = 0;

static void check(int ok, const char *what) {
    printf("%s %s\n", ok ? "PASS" : "FAIL", what);
    if (!ok) failures++;
}

/* Async (ABI 1.1) completion state, filled by the callback. */
static volatile int async_done = 0;
static rapidon_status_t async_status = RAPIDON_ERR_INTERNAL;
static uint16_t async_http = 0;

static void on_async(void *user_data, rapidon_status_t status,
                     rapidon_response_t *response, const char *error_message) {
    (void)user_data;
    (void)error_message;
    async_status = status;
    async_http = rapidon_response_status(response);
    rapidon_response_destroy(response); /* callback owns it */
    async_done = 1;
}

int main(int argc, char **argv) {
    const char *base = argc > 1 ? argv[1] : "http://127.0.0.1:8931";
    char url[512];

    printf("librapidon %s (ABI %u.%u) against %s\n", rapidon_version(),
           rapidon_abi_version() >> 16, rapidon_abi_version() & 0xffff, base);
    check(rapidon_version()[0] != '\0', "rapidon_version non-empty");

    rapidon_client_options_t opts;
    rapidon_client_options_init(&opts);
    opts.enable_capture = 1;

    rapidon_client_t *client = NULL;
    rapidon_status_t st = rapidon_client_create(&opts, &client);
    check(st == RAPIDON_OK && client != NULL, "rapidon_client_create");
    if (st != RAPIDON_OK) {
        printf("     %s: %s\n", rapidon_status_string(st), rapidon_last_error());
        return 1;
    }

    /* GET /health via the convenience helper. */
    snprintf(url, sizeof url, "%s/health", base);
    rapidon_response_t *resp = NULL;
    st = rapidon_client_get(client, url, &resp);
    check(st == RAPIDON_OK && resp != NULL, "rapidon_client_get /health");
    if (resp) {
        const uint8_t *body = NULL;
        size_t body_len = 0;
        check(rapidon_response_status(resp) == 200, "status == 200");
        check(rapidon_response_body(resp, &body, &body_len) == RAPIDON_OK &&
                  body_len > 0,
              "body present");
        check(body && strstr((const char *)body, "rapidon-testserver") != NULL,
              "body names the test server");
        const char *ct = rapidon_response_header_get(resp, "Content-Type");
        check(ct && strstr(ct, "application/json") != NULL,
              "Content-Type header readable");
        printf("     %s %s, %zu headers, %zu body bytes\n",
               rapidon_response_http_version(resp), rapidon_response_url(resp),
               rapidon_response_header_count(resp), body_len);
        rapidon_response_destroy(resp);
    }

    /* POST via the full request struct. */
    rapidon_header_t headers[] = {{"X-Rapidon-Test", "c-smoke"}};
    const char *payload = "{\"from\":\"c\"}";
    rapidon_request_t req;
    rapidon_request_init(&req);
    req.method = "POST";
    snprintf(url, sizeof url, "%s/api/echo", base);
    req.url = url;
    req.headers = headers;
    req.header_count = 1;
    req.body = (const uint8_t *)payload;
    req.body_len = strlen(payload);
    req.content_type = "application/json";
    resp = NULL;
    st = rapidon_client_send(client, &req, &resp);
    check(st == RAPIDON_OK && resp != NULL, "rapidon_client_send POST /api/echo");
    if (resp) {
        const uint8_t *body = NULL;
        size_t body_len = 0;
        rapidon_response_body(resp, &body, &body_len);
        check(rapidon_response_status(resp) == 200 &&
                  body && strstr((const char *)body, "\"c\"") != NULL,
              "POST payload echoed");
        rapidon_response_destroy(resp);
    }

    /* Capture + HAR. */
    size_t count = 0;
    st = rapidon_client_capture_count(client, &count);
    check(st == RAPIDON_OK && count == 2, "capture_count == 2");
    char *har = NULL;
    size_t har_len = 0;
    st = rapidon_client_export_har(client, &har, &har_len);
    check(st == RAPIDON_OK && har && har_len == strlen(har) &&
              strstr(har, "\"version\": \"1.2\"") != NULL,
          "export_har returns a HAR 1.2 document");
    rapidon_string_free(har);

    /* Error path: invalid URL, output NULL, message set. */
    resp = (rapidon_response_t *)0x1;
    st = rapidon_client_get(client, "not a url", &resp);
    check(st == RAPIDON_ERR_INVALID_URL && resp == NULL,
          "invalid URL -> RAPIDON_ERR_INVALID_URL, response NULL");
    check(rapidon_last_error()[0] != '\0' &&
              rapidon_last_error_code() == RAPIDON_ERR_INVALID_URL,
          "last_error message + code set");
    printf("     %s: %s\n", rapidon_status_string(st), rapidon_last_error());

    /* Async GET: returns immediately, callback completes it. */
    {
        char health[512];
        snprintf(health, sizeof health, "%s/health", base);
        st = rapidon_client_get_async(client, health, on_async, NULL);
        check(st == RAPIDON_OK, "rapidon_client_get_async queued");
        st = rapidon_client_shutdown(client, 10000);
        check(st == RAPIDON_OK && async_done == 1,
              "rapidon_client_shutdown drained async request");
        check(async_status == RAPIDON_OK && async_http == 200,
              "async callback received HTTP 200");
        size_t inflight = 99;
        st = rapidon_client_inflight_count(client, &inflight);
        check(st == RAPIDON_OK && inflight == 0, "inflight_count == 0 after drain");
    }

    rapidon_client_destroy(client);
    rapidon_client_destroy(NULL);   /* no-op, must not crash */
    rapidon_response_destroy(NULL); /* no-op, must not crash */

    printf("%s\n", failures == 0 ? "ALL PASS" : "FAILURES");
    return failures == 0 ? 0 : 1;
}
