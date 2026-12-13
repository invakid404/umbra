//! Run-local native entry admission. No namespace authority lives in this state.
use std::collections::VecDeque;

use umbra_core::{Architecture, OperationId, RegisterSet, TaskId, ThreadId};

#[derive(Clone)]
pub(super) struct Entry {
    pub task: TaskId,
    pub thread: ThreadId,
    pub image: u64,
    pub request: Request,
    pub lock_at_open: bool,
}

#[derive(Clone)]
pub(super) enum Request {
    Syscall(RegisterSet),
    Script(umbra_core::BytePath),
}

impl Request {
    pub fn launch_path(&self) -> Option<&umbra_core::BytePath> {
        match self {
            Self::Script(path) => Some(path),
            Self::Syscall(_) => None,
        }
    }
}

#[derive(Default)]
pub(super) enum Slot {
    #[default]
    Idle,
    Dispatching(Entry),
    AwaitingUnpreparedReturn(Entry),
    PreparedOwner(Entry, OperationId),
    Closing,
}

#[derive(Default)]
pub(super) struct Admission {
    pub slot: Slot,
    pub held: VecDeque<Entry>,
}

impl Slot {
    pub fn entry(&self) -> Option<&Entry> {
        match self {
            Self::Dispatching(entry)
            | Self::AwaitingUnpreparedReturn(entry)
            | Self::PreparedOwner(entry, _) => Some(entry),
            Self::Idle | Self::Closing => None,
        }
    }
}

/// Read the original Darwin open flags before decode loses the lock bits.
/// An unfamiliar register representation cannot safely establish absence of a
/// lock, so it receives the collision policy rather than waiting behind a peer.
pub(super) fn lock_at_open(registers: &RegisterSet) -> bool {
    if registers.architecture() != &Architecture::Aarch64 || registers.as_bytes().len() != 272 {
        return true;
    }
    let word = |slot: usize| {
        u64::from_le_bytes(
            registers.as_bytes()[slot * 8..slot * 8 + 8]
                .try_into()
                .unwrap(),
        )
    };
    let flags = match word(16) {
        5 | 398 => word(1),
        463 | 464 => word(2),
        _ => return false,
    };
    flags & (0x10 | 0x20) != 0 // Darwin O_SHLOCK and O_EXLOCK.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f311_open_lock_classification() {
        for (number, flag_slot) in [(5_u64, 1), (398, 1), (463, 2), (464, 2)] {
            for flags in [0_u64, 0x10, 0x20, 0x30] {
                let mut bytes = vec![0; 272];
                bytes[16 * 8..17 * 8].copy_from_slice(&number.to_le_bytes());
                bytes[flag_slot * 8..(flag_slot + 1) * 8].copy_from_slice(&flags.to_le_bytes());
                let registers = RegisterSet::new(Architecture::Aarch64, bytes).unwrap();
                assert_eq!(
                    lock_at_open(&registers),
                    flags != 0,
                    "open {number}, flags {flags}"
                );
            }
        }
        let short = RegisterSet::new(Architecture::Aarch64, vec![0; 8]).unwrap();
        assert!(lock_at_open(&short));
    }
}
