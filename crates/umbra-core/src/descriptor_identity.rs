//! Path-free observations of a stopped process's native descriptors.

use serde::{Deserialize, Serialize};

/// File identity used to validate provenance recorded by the supervisor.
/// This observation never supplies a logical or physical pathname.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorIdentity {
    /// Kernel device identifier.
    pub device: u32,
    /// Kernel inode number.
    pub inode: u64,
    /// Birth timestamp seconds.
    pub birth_seconds: i64,
    /// Birth timestamp fractional nanoseconds.
    pub birth_nanoseconds: i64,
    /// Native file type bits.
    pub file_type: u16,
}

/// An inspection distinguishes native error cases from an unverified directory.
/// Failure to inspect is an error, never evidence that a descriptor is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DescriptorInspection {
    /// Live directory identity.
    Directory(DescriptorIdentity),
    /// An open descriptor that cannot anchor a relative path.
    NonDirectory,
    /// The library's marked stand-in for a routed copy.
    Reserved,
    /// The descriptor number is not open.
    Closed,
}
