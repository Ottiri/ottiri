// The push opener in the Rust core (crates/ffi/src/push/cabi.rs), linked from
// OttiriFfiFramework.xcframework. The bridging header of the Notification Service Extension.
#ifndef OTTIRI_PUSH_H
#define OTTIRI_PUSH_H

#include <stdbool.h>
#include <stdint.h>

/// `{"show": {…}}` or `{"drop": "<code>", "text"?: "…"}`; free it with ottiri_push_free.
char *ottiri_push_open(const char *push_dir, const char *sealed, uint64_t now_ms, uint32_t lock_timeout_ms);
/// Whether enrollment `generation` is still current.
bool ottiri_push_current(const char *push_dir, const char *generation);
/// Calls post(ctx) only while `generation` is current, under the push lock Forget's wipe
/// takes. False: post was not called.
bool ottiri_push_post_if_current(const char *push_dir, const char *generation, uint32_t lock_timeout_ms,
                                 void (*post)(void *ctx), void *ctx);
void ottiri_push_free(char *s);

#endif
