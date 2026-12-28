/* Zero Process Crash: C ABI hostile-use test (docs/CRASH_AUDIT.md).
 *
 * Exercises the librapidon C ABI the way a buggy/hostile caller
 * would: double destroy, use-after-destroy, fabricated handles,
 * bogus declared sizes, NULLs everywhere, concurrent sends on one
 * client, destroy with async work in flight, and rapid
 * create/destroy churn. Every case must return a status code (or be
 * a documented no-op); the process must reach the end.
 *
 * Build (sanitizers on the C side; the Rust library itself is not
 * instrumented — see docs/CRASH_AUDIT.md for why):
 *   cargo build -p rapidon-ffi
 *   cc -g -fsanitize=address,undefined -I crates/rapidon-ffi/include \
 *      tests/crash_ffi_test.c -L target/debug -lrapidon \
 *      -Wl,-rpath,$PWD/target/debug -lpthread -ldl -lm \
 *      -o /tmp/crash_ffi_test
 *   cpp/build/rapidon_test_server 8937 &  # backlog 64; a Python
 *   # http.server (backlog 5) resets some of the 8 concurrent
 *   # connects and would fail the concurrency case spuriously
 *   /tmp/crash_ffi_test http://127.0.0.1:8937/health
 */
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "rapidon.h"

static int failures = 0;
static const char *url = "http://127.0.0.1:8931/health";

#define CHECK(name, cond)                                              \
    do {                                                               \
        printf("%s %s\n", (cond) ? "PASS" : "FAIL", name);             \
        if (!(cond)) failures++;                                       \
    } while (0)

static void *send_worker(void *arg) {
    rapidon_client_t *client = arg;
    for (int i = 0; i < 50; i++) {
        rapidon_response_t *resp = NULL;
        rapidon_status_t st = rapidon_client_get(client, url, &resp);
        if (st != RAPIDON_OK || resp == NULL ||
            rapidon_response_status(resp) != 200) {
            printf("  worker failure: st=%d err=%s http=%d\n", st,
                   rapidon_last_error(),
                   resp ? rapidon_response_status(resp) : -1);
            return (void *)1;
        }
        rapidon_response_destroy(resp);
        rapidon_response_destroy(resp); /* double destroy: no-op */
    }
    return NULL;
}

static volatile int async_done = 0;
static void async_cb(void *user_data, rapidon_status_t st,
                     rapidon_response_t *resp, const char *err) {
    (void)user_data;
    (void)err;
    if (st == RAPIDON_OK && resp != NULL) {
        rapidon_response_destroy(resp);
    }
    async_done++;
}

int main(int argc, char **argv) {
    if (argc > 1) url = argv[1];

    /* NULLs everywhere. */
    rapidon_client_destroy(NULL);
    rapidon_response_destroy(NULL);
    rapidon_string_free(NULL);
    rapidon_client_options_init(NULL);
    rapidon_request_init(NULL);
    CHECK("null.accessors",
          rapidon_response_status(NULL) == 0 &&
          rapidon_response_header_count(NULL) == 0 &&
          rapidon_response_url(NULL)[0] == '\0' &&
          rapidon_response_header_get(NULL, "x") == NULL);
    size_t count = 7;
    CHECK("null.client-inflight",
          rapidon_client_inflight_count(NULL, &count) ==
              RAPIDON_ERR_INVALID_ARGUMENT);
    CHECK("null.out-client",
          rapidon_client_create(NULL, NULL) ==
              RAPIDON_ERR_INVALID_ARGUMENT);

    rapidon_client_t *client = NULL;
    CHECK("create", rapidon_client_create(NULL, &client) == RAPIDON_OK &&
                        client != NULL);

    /* Bogus declared sizes must be rejected, not read. */
    rapidon_request_t req;
    rapidon_request_init(&req);
    req.method = "GET";
    req.url = url;
    req.header_count = (size_t)-1;
    rapidon_response_t *resp = NULL;
    CHECK("bogus.header-count",
          rapidon_client_send(client, &req, &resp) ==
                  RAPIDON_ERR_INVALID_ARGUMENT &&
              resp == NULL);
    req.header_count = 0;
    req.body = (const uint8_t *)"x";
    req.body_len = (size_t)-1;
    CHECK("bogus.body-len",
          rapidon_client_send(client, &req, &resp) ==
                  RAPIDON_ERR_INVALID_ARGUMENT &&
              resp == NULL);
    req.body = NULL;
    req.body_len = 5; /* NULL body with nonzero length */
    CHECK("bogus.null-body",
          rapidon_client_send(client, &req, &resp) ==
                  RAPIDON_ERR_INVALID_ARGUMENT);
    req.body_len = 0;
    req.method = "GE T"; /* invalid method */
    CHECK("bogus.method",
          rapidon_client_send(client, &req, &resp) ==
              RAPIDON_ERR_INVALID_ARGUMENT);
    req.method = "GET";
    req.url = "not a url";
    CHECK("bogus.url",
          rapidon_client_send(client, &req, &resp) != RAPIDON_OK);
    req.url = url;

    /* Concurrent sends on one shared client: 8 threads x 50. */
    pthread_t threads[8];
    for (int i = 0; i < 8; i++)
        pthread_create(&threads[i], NULL, send_worker, client);
    int worker_errors = 0;
    for (int i = 0; i < 8; i++) {
        void *ret = NULL;
        pthread_join(threads[i], &ret);
        if (ret != NULL) worker_errors++;
    }
    CHECK("concurrent.8x50-get", worker_errors == 0);

    /* Async + destroy with work in flight: callback runs first. */
    for (int i = 0; i < 20; i++) {
        rapidon_status_t st =
            rapidon_client_get_async(client, url, async_cb, NULL);
        if (st != RAPIDON_OK) worker_errors++;
    }
    rapidon_client_destroy(client); /* waits for the 20 callbacks */
    CHECK("async.destroy-waits", async_done == 20 && worker_errors == 0);

    /* Use-after-destroy + double destroy + fabricated handle. */
    rapidon_client_destroy(client);
    CHECK("stale.get",
          rapidon_client_get(client, url, &resp) ==
                  RAPIDON_ERR_INVALID_ARGUMENT &&
              resp == NULL);
    CHECK("stale.inflight",
          rapidon_client_inflight_count(client, &count) ==
              RAPIDON_ERR_INVALID_ARGUMENT);
    CHECK("stale.shutdown",
          rapidon_client_shutdown(client, 1) ==
              RAPIDON_ERR_INVALID_ARGUMENT);
    rapidon_client_t *fake = (rapidon_client_t *)(uintptr_t)0x1234;
    CHECK("fabricated.inflight",
          rapidon_client_inflight_count(fake, &count) ==
              RAPIDON_ERR_INVALID_ARGUMENT);
    rapidon_client_destroy(fake); /* no-op, must not crash */
    rapidon_string_free((char *)(uintptr_t)0x1234); /* foreign: no-op */
    CHECK("fabricated.destroy-noop", 1);

    /* Create/destroy churn. */
    int churn_errors = 0;
    for (int i = 0; i < 1000; i++) {
        rapidon_client_t *c = NULL;
        if (rapidon_client_create(NULL, &c) != RAPIDON_OK || c == NULL) {
            churn_errors++;
            break;
        }
        rapidon_client_destroy(c);
    }
    CHECK("churn.1000-create-destroy", churn_errors == 0);

    printf("RESULT: %s (%d failures)\n",
           failures ? "FAIL" : "ALL PASS", failures);
    return failures ? 1 : 0;
}
