pub mod crypto;
pub mod engine;
pub mod protocol;
pub mod secrets;
pub mod transport;

use std::sync::atomic::{AtomicU64, Ordering};

/// Observable zero-overhead diagnostics counters.
/// When sync is disabled (`SyncProvider::LocalOnly`), every counter stays strictly at `0`.
#[derive(Debug, Default)]
pub struct SyncDiagnostics {
    pub engine_inits: AtomicU64,
    pub threads_spawned: AtomicU64,
    pub http_requests: AtomicU64,
    pub secret_reads: AtomicU64,
    pub state_file_reads: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncDiagnosticsSnapshot {
    pub engine_inits: u64,
    pub threads_spawned: u64,
    pub http_requests: u64,
    pub secret_reads: u64,
    pub state_file_reads: u64,
}

impl SyncDiagnostics {
    pub fn snapshot(&self) -> SyncDiagnosticsSnapshot {
        SyncDiagnosticsSnapshot {
            engine_inits: self.engine_inits.load(Ordering::Acquire),
            threads_spawned: self.threads_spawned.load(Ordering::Acquire),
            http_requests: self.http_requests.load(Ordering::Acquire),
            secret_reads: self.secret_reads.load(Ordering::Acquire),
            state_file_reads: self.state_file_reads.load(Ordering::Acquire),
        }
    }
}
