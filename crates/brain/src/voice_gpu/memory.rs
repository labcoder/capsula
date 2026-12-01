//! Whether the GPU voice fits, and what a load's change in free memory shows. ggml-vulkan reports
//! free memory on the first discrete GPU as this process's budget there minus its own allocations,
//! never below zero, so the numbers show where this process allocated, not where Windows put it.

/// The most a load lowered free memory, in bytes: two loads in one worker on an RTX 3090 (24 GiB,
/// the pinned Vulkan natives, the worker's 1,536-token context) took 1,941,745,664 and
/// 1,938,292,736 [measured].
const MEASURED: u64 = 1_941_745_664;
/// The GPU memory the voice takes while speaking, in bytes: the worker's dedicated video memory
/// (the per-process WDDM counter, sampled each second) peaked at 1,956,282,368 speaking a short
/// English sentence on the same GPU, 7,352,320 above its 1,948,930,048 after the load [measured],
/// rounded up to 2 GiB.
pub(crate) const GPU_VOICE_BYTES: u64 = 2 << 30;
/// Free memory a load leaves for everything else, in bytes [guess].
pub(crate) const GPU_VOICE_HEADROOM: u64 = 256 << 20;
/// The least a load lowers free memory by when it lands on the GPU, in bytes: three quarters of
/// the load's [`MEASURED`] drop, which the per-process counter's 1,948,930,048 after the load
/// agrees with [guess for the fraction]. A load that never reached the device's own memory, a
/// split across devices, or a driver that reports no budget lowers it by less.
pub(crate) const SPILL_FLOOR: u64 = MEASURED / 4 * 3;
/// The least free memory a load may leave, in bytes: below it this process is at its budget, where
/// Windows starts moving its memory to shared memory, which the reported drop can't show [guess].
pub(crate) const BUDGET_FLOOR: u64 = 64 << 20;

/// Whether `free` bytes hold the voice and its headroom.
pub(crate) const fn admits(free: u64) -> bool {
    free >= GPU_VOICE_BYTES + GPU_VOICE_HEADROOM
}

/// Whether a load that took free memory from `before` to `after` bytes didn't land on the GPU:
/// free memory fell by less than a resident load takes.
pub(crate) const fn spilled(before: u64, after: u64) -> bool {
    before.saturating_sub(after) < SPILL_FLOOR
}

/// Whether a load that left `after` bytes free put this process at its budget.
pub(crate) const fn over_budget(after: u64) -> bool {
    after < BUDGET_FLOOR
}

#[cfg(test)]
mod tests {
    use super::{
        BUDGET_FLOOR, GPU_VOICE_BYTES, GPU_VOICE_HEADROOM, MEASURED, SPILL_FLOOR, admits,
        over_budget, spilled,
    };

    #[test]
    fn admission_needs_the_voice_and_its_headroom() {
        let need = GPU_VOICE_BYTES + GPU_VOICE_HEADROOM;
        assert_eq!(need, 2_415_919_104);
        assert!(admits(need));
        assert!(admits(u64::MAX));
        assert!(!admits(need - 1));
        assert!(!admits(0));
    }

    #[test]
    fn a_load_that_frees_less_than_the_floor_spilled() {
        let before = 24 << 30;
        assert!(!spilled(before, before - SPILL_FLOOR));
        assert!(!spilled(before, 0));
        assert!(spilled(before, before - SPILL_FLOOR + 1));
        assert!(spilled(before, before));
        assert!(spilled(before, before + 1));
        assert_eq!(SPILL_FLOOR, 1_456_309_248);
        for measured in [MEASURED, 1_938_292_736] {
            assert!(!spilled(before, before - measured), "{measured}");
        }
    }

    #[test]
    fn a_load_that_leaves_less_than_the_floor_is_over_budget() {
        assert_eq!(BUDGET_FLOOR, 67_108_864);
        assert!(!over_budget(BUDGET_FLOOR));
        assert!(!over_budget(22_968_430_592));
        assert!(over_budget(BUDGET_FLOOR - 1));
        assert!(over_budget(0));
    }
}
