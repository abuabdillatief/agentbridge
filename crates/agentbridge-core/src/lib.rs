//! AgentBridge core library.
//!
//! Provides shared protocol types, mTLS + Ed25519 identity and pairing,
//! network discovery (`TailscaleProvider`, `SshFallbackProvider`),
//! filesystem mount backends (`nfsserve` on macOS, `fuser` on Linux),
//! and the remote execution client.

pub mod bootstrap;
pub mod client;
pub mod discovery;
pub mod error;
pub mod identity;
#[cfg(feature = "mount")]
pub mod mount;
pub mod protocol;
pub mod store;
pub mod tls;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_COMPANION_PORT: u16 = 48721;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_is_positive() {
        assert_eq!(PROTOCOL_VERSION, 1);
        assert_eq!(DEFAULT_COMPANION_PORT, 48721);
    }
}
