//! pe-net (WS-net, @shader-lang). Transport (seam S4): direct QUIC connections from an invite, five lanes, the rate
//! budget, the session clock.
//!
//! Specification: docs/spec/transport.md. Built sans-IO (transport.md 7): every module takes time and bytes as
//! inputs and returns bytes and events, so the harness drives exactly the production code.
//!
//! - [`core`]: the sans-IO `Core` (7): quinn-proto's endpoint and connections, the lanes over them, the lifecycle.
//! - [`browse`]: the browse connection's wire format and limits (6.9).
//! - [`budget`]: one link's rate budget, delay guard and ride gate (4).
//! - [`clock`]: the session clock (5) and the published `FrameClock` model (5.7).
//! - [`lanes`]: one link's lanes (3): framing, reliability, the pose slot, the stream path.
//! - [`lifecycle`]: the hello, the welcome and the close reasons (6.3-6.6).
//! - [`mux`]: one UDP socket for every session of a process, routing by connection id and tag (6.1).
//! - [`standing`]: the standing connections, one to each player this machine shares a secret with (6.12).
//! - [`status`]: the status query and its reply on the session's socket (6.8).
//! - [`thread`]: the network thread and the simulation thread's handle (7).
//! - [`udp`]: receiving on a UDP socket with a deadline and no socket timeout (7).
//! - [`window`]: how many stream bytes quinn may hold of one link (4.2).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod browse;
pub mod budget;
pub mod clock;
pub mod core;
pub mod lanes;
pub mod lifecycle;
pub mod mux;
pub mod outage;
pub mod presence;
pub mod standing;
pub mod status;
pub mod thread;
pub mod udp;
pub mod voice_tier;
pub mod window;
