//! ATLAS core: cluster state machine, transactions, recovery, policy integration.

pub mod cluster;
pub mod json;
pub mod metrics;
pub mod model;
pub mod parse;
pub mod scheduler;
pub mod state;
pub mod util;
pub mod wal;

pub use cluster::*;
pub use model::*;
pub use scheduler::Scheduler;
pub use state::{Event, State};

#[derive(Debug, Clone)]
pub enum AtlasError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
    Capacity(String),
    Quota(String),
    IdempotencyConflict,
    IdempotentReplay(String),
    PolicyUnavailable(String),
    Optimizer(String),
    Wal(String),
    Alloc(String),
    CrashSimulated,
    Internal(String),
}

impl AtlasError {
    /// HTTP status code used by the REST layer.
    pub fn status(&self) -> u16 {
        match self {
            AtlasError::Invalid(_) => 400,
            AtlasError::NotFound(_) => 404,
            AtlasError::Conflict(_) | AtlasError::IdempotencyConflict => 409,
            AtlasError::Capacity(_) => 409,
            AtlasError::Quota(_) => 403,
            AtlasError::PolicyUnavailable(_) => 503,
            AtlasError::Optimizer(_) => 422,
            AtlasError::Wal(_) | AtlasError::Alloc(_) | AtlasError::Internal(_) => 500,
            AtlasError::CrashSimulated => 500,
            AtlasError::IdempotentReplay(_) => 200,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            AtlasError::Invalid(_) => "invalid",
            AtlasError::NotFound(_) => "not_found",
            AtlasError::Conflict(_) => "conflict",
            AtlasError::Capacity(_) => "capacity_exhausted",
            AtlasError::Quota(_) => "quota_exceeded",
            AtlasError::IdempotencyConflict => "idempotency_conflict",
            AtlasError::IdempotentReplay(_) => "idempotent_replay",
            AtlasError::PolicyUnavailable(_) => "policy_unavailable",
            AtlasError::Optimizer(_) => "optimizer_error",
            AtlasError::Wal(_) => "wal_error",
            AtlasError::Alloc(_) => "allocator_error",
            AtlasError::CrashSimulated => "crash_simulated",
            AtlasError::Internal(_) => "internal",
        }
    }

    pub fn message(&self) -> String {
        match self {
            AtlasError::Invalid(s)
            | AtlasError::NotFound(s)
            | AtlasError::Conflict(s)
            | AtlasError::Capacity(s)
            | AtlasError::Quota(s)
            | AtlasError::PolicyUnavailable(s)
            | AtlasError::Optimizer(s)
            | AtlasError::Wal(s)
            | AtlasError::Alloc(s)
            | AtlasError::Internal(s)
            | AtlasError::IdempotentReplay(s) => s.clone(),
            AtlasError::IdempotencyConflict => "idempotency key reused with a different body".into(),
            AtlasError::CrashSimulated => "simulated crash after the requested phase".into(),
        }
    }
}

pub type AtlasResult<T> = Result<T, AtlasError>;
