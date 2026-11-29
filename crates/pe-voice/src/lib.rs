//! In-game voice, device-free (AV1; S:\orgtree\...\voice-eng\voice-design.md, reviewed by @shader-reviewer).
//!
//! Voice is network presentation, never simulation input (user ruling). This crate holds what
//! is testable without a device: the voice packet pe-net carries as opaque bytes ([`packet`]), the per-speaker
//! jitter buffer that decides what to decode next ([`jitter`]), and the per-speaker admission limits that keep
//! one peer from flooding the voice thread ([`limits`]). Capture, the codec and playback are wired in pe-app.
//!
//! Times are nanoseconds on the app's host clock, passed in, so every test runs on simulated time.

pub mod capture;
pub mod jitter;
pub mod limits;
pub mod packet;
pub mod ring;
pub mod speaker;

/// The voice sample rate: Opus's and Steam Audio's (pe-app steam_audio::mix::RATE).
pub const RATE: u32 = 48_000;
/// One voice frame: 20 ms.
pub const FRAME_MS: u64 = 20;
/// Samples per channel in one frame.
pub const FRAME_SAMPLES: usize = (RATE as u64 * FRAME_MS / 1000) as usize;
/// Nanoseconds in one frame.
pub const FRAME_NS: u64 = FRAME_MS * 1_000_000;

#[cfg(test)]
mod tests {
    /// pe-voice stays device-free and off the simulation (@engine-architect): its normal dependencies
    /// are only pure-Rust DSP, never an audio host (cpal), the network, or a simulation crate.
    #[test]
    fn pe_voice_depends_only_on_pure_dsp_crates() {
        const ALLOWED: &[&str] = &["opus-rs", "nnnoiseless"];
        let manifest = include_str!("../Cargo.toml");
        let mut section = "";
        for line in manifest.lines().map(str::trim) {
            if line.starts_with('[') {
                section = line;
                continue;
            }
            if section != "[dependencies]" || line.is_empty() || line.starts_with('#') {
                continue;
            }
            let name = line.split(['=', ' ']).next().unwrap_or_default();
            assert!(ALLOWED.contains(&name), "pe-voice may not depend on {name}: {line}");
        }
        assert!(!manifest.contains("[target."), "no platform-specific dependencies in pe-voice");
    }
}
