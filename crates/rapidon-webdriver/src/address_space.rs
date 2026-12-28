//! Address-space (RLIMIT_AS) guard — round 7, task 10.
//!
//! Measured on the release-dist driver (2026-12-27, x86_64 Linux):
//!
//! - Process VmSize before any session: ~217 MB.
//! - Session creation alone (lazy JS init): +~131 MB per session.
//! - First JS initialisation (V8 isolate + Oilpan CagedHeap
//!   reservation): VmSize jumps to ~18.4 GB steady, VmPeak ~34.2 GB
//!   under a 36 GiB `ulimit -v` (~51 GB peak when unlimited — V8
//!   sizes its cage reservations to what the address space allows).
//! - Each additional session that initialises JS: +~0.79 GB steady
//!   (+~0.13 GB for the session thread/runtime itself).
//! - Under `ulimit -v 1500000` (1.5 GB) the first JS use in *any*
//!   session dies with SIGTRAP ("Fatal process out of memory:
//!   Oilpan: CagedHeap reservation"), killing every session.
//!   First JS init still dies at a 34 GiB limit and first succeeds
//!   at 36 GiB.
//!
//! Round 11 re-measurement (2026-12-28, norender release-dist,
//! first-JS trials per limit): the 36 GiB threshold was not safe.
//! V8 first tries a 48 GiB cage reservation, falls back to
//! 32 GiB, and intermittently aborts instead of falling back
//! when a finite limit is in the 38-48 GiB range (deaths:
//! 38 GiB 2/24, 40 GiB 1/24, 42 GiB 3/24, 44 GiB 5/60,
//! 45 GiB 3/12, 48 GiB 1/18 plus the crash_js_hostile death at
//! its 48 GiB limit). At >= 52 GiB the 48 GiB reservation fits
//! (VmPeak ~48.6 GiB) and no death was measured (52 GiB 24/24,
//! 49-51 GiB 12/12 each). The guard threshold is therefore
//! 52 GiB: below it JS init is refused explicitly and the
//! driver stays alive, instead of a ~5% process death.
//!
//! `catch_unwind` cannot contain this: it catches Rust panics, not
//! the SIGTRAP/abort V8 raises on a fatal OOM (verified with a
//! standalone probe: panic -> caught, raise(SIGTRAP) -> exit 133,
//! abort -> exit 134, `catch_unwind` never returns). The only real
//! fix is a pre-check: read RLIMIT_AS from `/proc/self/limits`,
//! compute how many sessions the address space can hold, and
//! refuse extra sessions / JS initialisation with an explicit
//! error instead of letting V8 abort the whole process.
//!
//! Model (measured, deliberately conservative):
//! - JS initialisation requires RLIMIT_AS >= 52 GiB (round 11:
//!   the 48 GiB cage reservation V8 tries first must fit).
//!   Below that, session creation still succeeds (it is lazy and
//!   cheap) but the first JS-needing command returns an explicit
//!   error; non-JS commands (url/title/timeouts/delete) keep
//!   working and the process stays alive.
//! - Session cap = 1 + (limit - 52 GiB) / 1 GiB, at least 1. The
//!   single always-allowed session is the lazy, no-JS one above;
//!   the 1 GiB per extra session covers the measured ~0.92 GiB
//!   marginal reservation with margin.
//!
//! Honest limits: on platforms without `/proc/self/limits`
//! (Windows, macOS) the limit is unknown and no cap is applied.
//! The check is a pre-check, not a reservation: two sessions
//! initialising JS in the same instant share the one global cage,
//! and a limit lowered after JS already initialised is not
//! re-policed for pages that already have JS.

use serde_json::{json, Value};

const GIB: u64 = 1024 * 1024 * 1024;

/// Minimum RLIMIT_AS for the first V8/Oilpan cage reservation to
/// succeed reliably. Round 11 measured intermittent SIGTRAP
/// deaths at every finite limit from 38 to 48 GiB and none at
/// >= 52 GiB (see module docs).
pub(crate) const JS_MIN_ADDRESS_SPACE_BYTES: u64 = 52 * GIB;

/// Marginal address-space reservation per additional session
/// (measured ~0.92 GiB steady; rounded up).
pub(crate) const PER_SESSION_BYTES: u64 = GIB;

/// Soft RLIMIT_AS in bytes, or `None` when unlimited / unknown.
pub(crate) fn address_space_limit() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/limits").ok()?;
    parse_address_space_limit(&text)
}

/// Current VmSize in bytes, or `None` when unknown.
pub(crate) fn vm_size() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_size(&text)
}

fn parse_address_space_limit(limits: &str) -> Option<u64> {
    for line in limits.lines() {
        if let Some(rest) = line.strip_prefix("Max address space") {
            // "<soft> <hard> bytes"; soft may be "unlimited".
            let soft = rest.split_whitespace().next()?;
            if soft == "unlimited" {
                return None;
            }
            return soft.parse::<u64>().ok();
        }
    }
    None
}

fn parse_vm_size(status: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmSize:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

/// How many concurrent sessions `limit` bytes of address space can
/// hold. Always at least 1: creating one lazy session is cheap
/// (~131 MB) and JS use inside it is guarded separately.
pub(crate) fn session_cap(limit: u64) -> usize {
    if limit < JS_MIN_ADDRESS_SPACE_BYTES {
        return 1;
    }
    let extra = (limit - JS_MIN_ADDRESS_SPACE_BYTES) / PER_SESSION_BYTES;
    1usize.saturating_add(extra as usize)
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / GIB as f64
}

/// Refuse a new session when the address space cannot hold it.
/// `existing` is the current live session count.
pub(crate) fn check_new_session(existing: usize) -> Result<(), String> {
    let Some(limit) = address_space_limit() else {
        return Ok(());
    };
    let cap = session_cap(limit);
    if existing >= cap {
        return Err(format!(
            "address space limit (ulimit -v / RLIMIT_AS) is {:.1} GiB, \
             which holds at most {cap} RAPIDON session(s): the V8/Oilpan \
             cage needs >= {:.0} GiB of virtual address space and each \
             extra session reserves ~{:.0} GiB. Raise ulimit -v or close \
             an existing session",
            gib(limit),
            gib(JS_MIN_ADDRESS_SPACE_BYTES),
            gib(PER_SESSION_BYTES),
        ));
    }
    Ok(())
}

/// Refuse JS initialisation that would make V8 abort the process.
/// Called before the first JS-needing command on a page without JS.
pub(crate) fn check_js_init() -> Result<(), String> {
    let Some(limit) = address_space_limit() else {
        return Ok(());
    };
    if limit < JS_MIN_ADDRESS_SPACE_BYTES {
        return Err(format!(
            "insufficient virtual address space for the V8/Oilpan cage: \
             ulimit -v / RLIMIT_AS is {:.1} GiB, RAPIDON needs >= {:.0} GiB \
             to initialise JavaScript (measured cage peak). Raise \
             ulimit -v (e.g. `ulimit -v unlimited`) and retry; the \
             session and driver remain usable for non-JS commands",
            gib(limit),
            gib(JS_MIN_ADDRESS_SPACE_BYTES),
        ));
    }
    // Cage already fits in principle; still refuse when the current
    // reservations leave less than one session's marginal space, so
    // a new isolate cannot abort the process either.
    if let Some(vm) = vm_size() {
        if limit.saturating_sub(vm) < PER_SESSION_BYTES {
            return Err(format!(
                "insufficient free virtual address space for a new V8 \
                 isolate: {:.1} GiB used of {:.1} GiB ulimit -v / \
                 RLIMIT_AS. Raise ulimit -v or close a session; the \
                 driver remains alive",
                gib(vm),
                gib(limit),
            ));
        }
    }
    Ok(())
}

/// `/status` transparency: what the guard measured and computed.
pub(crate) fn status_json() -> Value {
    match address_space_limit() {
        Some(limit) => json!({
            "limitBytes": limit,
            "vmSizeBytes": vm_size(),
            "sessionCap": session_cap(limit),
            "jsMinBytes": JS_MIN_ADDRESS_SPACE_BYTES,
            "perSessionBytes": PER_SESSION_BYTES,
        }),
        None => json!({
            "limitBytes": Value::Null,
            "vmSizeBytes": vm_size(),
            "sessionCap": Value::Null,
            "jsMinBytes": JS_MIN_ADDRESS_SPACE_BYTES,
            "perSessionBytes": PER_SESSION_BYTES,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_finite_limit() {
        let text = "Limit                     Soft Limit           Hard Limit           Units\n\
                    Max address space         1536000000           1536000000           bytes\n";
        assert_eq!(parse_address_space_limit(text), Some(1_536_000_000));
    }

    #[test]
    fn parses_unlimited_and_missing() {
        let text = "Max address space         unlimited            unlimited            bytes\n";
        assert_eq!(parse_address_space_limit(text), None);
        assert_eq!(parse_address_space_limit("Max cpu time  unlimited\n"), None);
    }

    #[test]
    fn parses_vm_size() {
        assert_eq!(
            parse_vm_size("VmPeak:\t 51041044 kB\nVmSize:\t 18411748 kB\n"),
            Some(18_411_748 * 1024)
        );
        assert_eq!(parse_vm_size("Name:\tdriver\n"), None);
    }

    #[test]
    fn cap_model() {
        // 1.5 GB ulimit: one lazy session, JS guarded separately.
        assert_eq!(session_cap(1_536_000_000), 1);
        assert_eq!(session_cap(JS_MIN_ADDRESS_SPACE_BYTES - 1), 1);
        assert_eq!(session_cap(JS_MIN_ADDRESS_SPACE_BYTES), 1);
        assert_eq!(session_cap(40 * GIB), 1);
        assert_eq!(session_cap(56 * GIB), 5);
        assert_eq!(session_cap(100 * GIB), 49);
    }
}
