#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{current_platform, linux_platform};
// EVERYFILE PATCH: activation tokens handed over by another process (see EVERYFILE-PATCH.md).
pub use linux::{activation_token_request, hand_activation_token};
