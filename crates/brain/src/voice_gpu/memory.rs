//! Whether the GPU voice fits, and whether it really landed in the GPU's own memory. Both read the
//! free memory ggml reports for the first discrete GPU.

/// The most a load lowered free memory, in bytes: two loads in one worker on Rez (RTX 3090, the
/// pinned Vulkan natives, the worker's 1,536-token context) took 1,941,745,664 and 1,938,292,736
/// [measured].
const MEASURED: u64 = 1_941_745_664;
/// The GPU memory the loaded voice takes, in bytes: [`MEASURED`] rounded up to 2 GiB.
pub(super) const GPU_VOICE_BYTES: u64 = 2 << 30;
/// Free memory a load leaves for everything else, in bytes [guess].
pub(super) const GPU_VOICE_HEADROOM: u64 = 256 << 20;
/// The least a resident load lowers free memory by, in bytes: three quarters of [`MEASURED`].
/// What a driver puts in shared memory doesn't lower it [guess for the fraction].
pub(super) const SPILL_FLOOR: u64 = MEASURED / 4 * 3;

/// Whether `free` bytes hold the voice and its headroom.
pub(super) const fn admits(free: u64) -> bool {
    free >= GPU_VOICE_BYTES + GPU_VOICE_HEADROOM
}

/// Whether a load that took free memory from `before` to `after` bytes went to shared memory:
/// the driver placed what didn't fit outside the GPU, so free memory fell by less than a resident
/// load takes.
pub(super) const fn spilled(before: u64, after: u64) -> bool {
    before.saturating_sub(after) < SPILL_FLOOR
}

#[cfg(test)]
mod tests {
    use super::{GPU_VOICE_BYTES, GPU_VOICE_HEADROOM, MEASURED, SPILL_FLOOR, admits, spilled};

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
}
