//! Single-use spawn authorization vocabulary.
use crate::{TaskId, ThreadId};
use serde::{Deserialize, Serialize};

/// Identity of one stopped parent's spawn operation; never reused after exec.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SpawnToken {
    /// Provider run generation.
    pub run_generation: u64,
    /// Parent task, including its acquisition generation.
    pub parent: TaskId,
    /// Parent image generation.
    pub exec_generation: u64,
    /// Issuing thread, including its generation.
    pub thread: ThreadId,
    /// Monotonic sequence within the provider run.
    pub sequence: u64,
}

/// A captured action; unsupported opcodes retain their caller-order position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpawnAction {
    /// Close one kernel descriptor in the child.
    Close(i32),
    /// Duplicate a kernel descriptor onto another kernel descriptor number.
    Dup2(i32, i32),
    /// Explicitly retain a kernel descriptor across spawn.
    Inherit(i32),
    /// Refused opcode retained until ordered supervisor validation.
    Unsupported(i32),
    /// Local starting directory, without the packed field's terminator.
    Chdir(Vec<u8>),
}

/// One replacement in original caller order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnPath {
    /// Original action index.
    pub index: u8,
    /// Captured path, excluding NUL.
    pub original: Vec<u8>,
    /// Absolute kernel name, or empty for a guaranteed failure.
    pub target: Vec<u8>,
    /// Native answer for the first guaranteed failure.
    pub failure: Option<i32>,
}

/// A separate, single-use message before authorization of a local spawn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnDirectories {
    /// Binds the capture, thread, parent, generation and descriptor epoch.
    pub authorization: SpawnAuthorization,
    /// Exactly one entry per starting-directory action.
    pub paths: Vec<SpawnPath>,
    /// Device and inode of the expected final kernel directory.
    pub expected: Option<[u8; 16]>,
}

impl SpawnAction {
    /// Exact refusal for an unsupported opcode, shared by policy and execution.
    pub fn unsupported_diagnostic(&self) -> Option<String> {
        let Self::Unsupported(opcode) = self else {
            return None;
        };
        let name = match opcode {
            0 => "OPEN".into(),
            4 => "FILEPORT_DUP2".into(),
            5 => "CHDIR".into(),
            6 => "FCHDIR".into(),
            other => other.to_string(),
        };
        Some(format!("spawn unsupported action {name}"))
    }
}

/// Immutable policy accompanying the platform's captured bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnPlan {
    /// SHA-256 of the normalized attribute and action snapshot.
    pub digest: [u8; 32],
    /// Captured actions in order, including descriptor operands and directory paths.
    pub actions: Vec<SpawnAction>,
    /// Drop all logical descriptors; virtual explicit inheritance is refused.
    pub close_on_exec_default: bool,
}

/// Supervisor response bound to a particular snapshot and logical-table epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnAuthorization {
    /// The single operation authorized.
    pub token: SpawnToken,
    /// Must match the captured plan's digest.
    pub digest: [u8; 32],
    /// Supervisor's logical-table epoch at validation.
    pub table_generation: u64,
}
