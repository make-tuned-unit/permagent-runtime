//! The one tokio runtime builder for the Permagent binaries.
//!
//! `permagent` (CLI) and `permagentd` (server) both build their runtime here
//! instead of with `#[tokio::main]`, so the worker-thread stack size is set in
//! exactly one place.
//!
//! ## Why (D1, 2026-10-19)
//!
//! `#[tokio::main]` gives every runtime thread tokio's default 2 MiB stack. The
//! headless CLI aborted with `thread 'tokio-rt-worker' has overflowed its stack`
//! the first time a reviewer round ran (3 of 3 CLI27 runs). Every faulting
//! thread was a tokio worker, and the stacks were only 81–124 frames deep: not
//! runaway recursion, but a handful of very large async poll frames —
//! `dispatch_goal_fn` → `handle_goal_completion` → `auto_land_headless_goal` →
//! `independent_review_before_auto_land` (or `acceptance_wiring::
//! settle_by_filter` → `plan_landing` → `score_candidate`) →
//! `review_goal_diff_with_cross_family_reviewer_inner` → `obtain_reviewer_round`
//! (inside `StepHandle::scope` and two `TaskLocalFuture` scopes) →
//! `obtain_reviewer_round_inner` → `call_reviewer_provider*` →
//! `providers::init::create` → `OpenAiProvider::from_env` → `Config::get_secrets`
//! → `Config::load` → `config::base::parse_yaml_content`. One run overflowed in
//! the `TaskLocalFuture` polls before the provider was even constructed. The
//! same binary run with `RUST_MIN_STACK` at 64 MiB reached the review and landed.
//!
//! ## Cost
//!
//! A thread stack is reserved address space, committed page by page only as it
//! is touched, so 64 MiB per thread is not 64 MiB of resident memory.
//! `thread_stack_size` applies to every thread the runtime spawns: the workers
//! are themselves started from the blocking pool, which uses the same size.
//!
//! `PERMAGENT_RUNTIME_THREAD_STACK_MIB` overrides the size in whole MiB,
//! clamped to 4..=1024. Anything that does not parse as a whole number falls
//! back to the 64 MiB default.

/// Environment variable that overrides the runtime thread stack size (MiB).
pub const THREAD_STACK_MIB_ENV: &str = "PERMAGENT_RUNTIME_THREAD_STACK_MIB";

/// Default runtime thread stack size, MiB.
pub const DEFAULT_THREAD_STACK_MIB: usize = 64;

const MIN_THREAD_STACK_MIB: usize = 4;
const MAX_THREAD_STACK_MIB: usize = 1024;
const MIB: usize = 1024 * 1024;

/// Pure: the stack size in MiB for a raw override value. `None` or a value
/// that is not a whole number gives the default; a whole number is clamped to
/// 4..=1024.
pub fn parse_stack_mib(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map(|mib| mib.clamp(MIN_THREAD_STACK_MIB, MAX_THREAD_STACK_MIB))
        .unwrap_or(DEFAULT_THREAD_STACK_MIB)
}

/// The runtime thread stack size in bytes, from [`THREAD_STACK_MIB_ENV`].
pub fn worker_stack_bytes() -> usize {
    parse_stack_mib(std::env::var(THREAD_STACK_MIB_ENV).ok().as_deref()) * MIB
}

/// The multi-thread runtime `#[tokio::main]` would build (all drivers enabled,
/// one worker per core, tokio's thread name), with [`worker_stack_bytes`] of
/// stack per thread.
///
/// On macOS this also sets the iCloud download policy (see [`crate::icloud`]):
/// ON for the process, so every child can download iCloud-only files, and OFF
/// for this thread and every runtime thread, so the daemon's own code never
/// stalls on a download. Call it from the thread that runs the root future.
pub fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    crate::icloud::init_daemon_policy();
    build_runtime_with_stack(worker_stack_bytes())
}

fn build_runtime_with_stack(stack_bytes: usize) -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("tokio-rt-worker")
        .thread_stack_size(stack_bytes)
        .on_thread_start(crate::icloud::thread_start_hook)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_size_defaults_to_64_mib_when_unset_or_not_a_whole_number() {
        assert_eq!(parse_stack_mib(None), 64);
        for raw in ["", "abc", "-1", "16.5", "99999999999999999999999"] {
            assert_eq!(parse_stack_mib(Some(raw)), 64, "{raw:?}");
        }
    }

    #[test]
    fn stack_size_override_is_whole_mib_clamped_to_4_through_1024() {
        assert_eq!(parse_stack_mib(Some("16")), 16);
        assert_eq!(parse_stack_mib(Some(" 128 ")), 128);
        assert_eq!(parse_stack_mib(Some("0")), 4);
        assert_eq!(parse_stack_mib(Some("1")), 4);
        assert_eq!(parse_stack_mib(Some("99999")), 1024);
    }

    const FRAME_BYTES: usize = 64 * 1024;
    const DEPTH: usize = 96;

    /// One 64 KiB frame per level, kept live across the recursive call so the
    /// compiler can neither elide the buffer nor turn the call into a loop.
    #[inline(never)]
    fn deep_frames(depth: usize) -> usize {
        let mut frame = [0u8; FRAME_BYTES];
        let _ = std::hint::black_box(&mut frame);
        let below = if depth == 0 {
            0
        } else {
            deep_frames(depth - 1)
        };
        let _ = std::hint::black_box(&frame);
        below + 1
    }

    /// A task on a runtime worker survives ~6 MiB of stack, three times the
    /// 2 MiB `#[tokio::main]` default that overflowed under the reviewer round.
    ///
    /// No 2 MiB control is executed: the same recursion on a runtime built
    /// with `thread_stack_size(2 * MIB)` would abort the whole test process
    /// (a stack overflow is not a panic, so libtest cannot catch it).
    #[test]
    fn a_spawned_task_survives_recursion_deeper_than_the_old_two_mib_stack() {
        const {
            assert!(DEPTH * FRAME_BYTES > 2 * MIB);
        }
        let runtime =
            build_runtime_with_stack(parse_stack_mib(None) * MIB).expect("the runtime builds");
        let frames = runtime.block_on(async {
            tokio::spawn(async { deep_frames(DEPTH) })
                .await
                .expect("the spawned task completes")
        });
        assert_eq!(frames, DEPTH + 1);
    }
}
