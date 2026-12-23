//! Reviewed packed-spawn layouts and owned kernel backing.
//! Decoding owns every byte; no caller pointer is forwarded to the kernel.
use crate::unsupported;
use umbra_core::Result;

pub(crate) fn routed_group(policy: umbra_core::PersistencePolicy, interpose: bool) -> bool {
    interpose && policy == umbra_core::PersistencePolicy::NfsClientFsync
}
pub(crate) fn local_development(policy: umbra_core::PersistencePolicy, interpose: bool) -> bool {
    !interpose && policy == umbra_core::PersistencePolicy::LocalDevelopment
}

pub(crate) const DESCRIPTOR_BYTES: usize = 144;
pub(crate) const ATTRIBUTE_BYTES: usize = 248;
pub(crate) const ACTION_STRIDE: usize = 1040;
pub(crate) const MAX_ACTIONS: usize = 64;
pub(crate) const REGION_BYTES: usize = 81920;
#[cfg(test)]
pub(crate) const ACTION_OFFSET: usize = 416;

/// Immutable byte contract, selected only by host qualification.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub id: &'static str,
    pub attribute_bytes: usize,
    pub kernel_prefix: usize,
    pub attribute_offset: usize,
    pub action_offset: usize,
    pub pid_offset: usize,
    pub region_bytes: usize,
}

pub(crate) static LEGACY: Layout = Layout {
    id: "25F80-v2",
    attribute_bytes: 248,
    kernel_prefix: 192,
    attribute_offset: 144,
    action_offset: 416,
    pid_offset: 400,
    region_bytes: 81920,
};
pub(crate) static CURRENT: Layout = Layout {
    id: "26B131-v1",
    attribute_bytes: 256,
    kernel_prefix: 200,
    attribute_offset: 144,
    action_offset: 416,
    pid_offset: 400,
    region_bytes: 81920,
};

impl Layout {
    pub fn baseline(&self) -> Vec<u8> {
        let mut bytes = vec![0; self.attribute_bytes];
        bytes[56] = 1;
        bytes[68..80].fill(0xff);
        bytes[112..128].fill(0xff);
        bytes
    }

    fn padding(&self, offset: usize) -> bool {
        // Only the published legacy padding is normalized. Current gaps
        // remain zero-required until the running kernel proves them unused.
        self.id == LEGACY.id && matches!(offset, 2..=3 | 66..=67 | 107 | 169)
    }
}

/// The allocator and writer must both cover the kernel-selected prefix,
/// independently of the descriptor's advertised attribute allocation.
#[derive(Debug)]
pub(crate) struct BackingPlan {
    pub allocation_bytes: usize,
    pub written_bytes: usize,
    attribute_storage: usize,
}

impl BackingPlan {
    pub fn validate(&self, layout: &Layout, action_bytes: usize) -> Result<()> {
        let fits = |offset: usize, len: usize, limit: usize| {
            offset.checked_add(len).is_some_and(|end| end <= limit)
        };
        if self.attribute_storage < layout.kernel_prefix
            || !fits(
                layout.attribute_offset,
                layout.kernel_prefix,
                self.allocation_bytes,
            )
            || !fits(
                layout.attribute_offset,
                layout.kernel_prefix,
                self.written_bytes,
            )
            || !fits(
                layout.attribute_offset,
                self.attribute_storage,
                layout.pid_offset,
            )
            || !fits(layout.pid_offset, 4, self.allocation_bytes)
            || !fits(layout.pid_offset, 4, self.written_bytes)
            || !fits(layout.action_offset, action_bytes, self.allocation_bytes)
            || !fits(layout.action_offset, action_bytes, self.written_bytes)
            || self.written_bytes > self.allocation_bytes
        {
            return Err(malformed());
        }
        Ok(())
    }
}

/// Every component must be queried successfully. A missing observation cannot
/// become a wildcard, including on hosted CI (which tests synthetic profiles).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Profile {
    pub architecture: String,
    pub product_version: String,
    pub build: String,
    pub release: String,
    pub kernel: String,
    pub image_uuid: [u8; 16],
}

impl Profile {
    pub(crate) fn qualified() -> Self {
        Self {
            architecture: "arm64".into(),
            product_version: "26.5.1".into(),
            build: "25F80".into(),
            release: "25.5.0".into(),
            kernel: "Darwin Kernel Version 25.5.0: Mon Apr 27 20:41:26 PDT 2026; root:xnu-12377.121.6~2/RELEASE_ARM64_T8132".into(),
            image_uuid: [
                0xcc, 0x1c, 0xf9, 0x85, 0xbc, 0x65, 0x37, 0x25,
                0x80, 0x9f, 0x4c, 0x1e, 0x36, 0xb8, 0xf4, 0xba,
            ],
        }
    }

    pub(crate) fn admit(observed: Option<&Self>) -> Result<()> {
        if observed != Some(&Self::qualified()) {
            return Err(unsupported("spawn ABI profile mismatch"));
        }
        Ok(())
    }
}

use umbra_core::SpawnAction as Action;

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    layout: &'static Layout,
    pub attributes: Vec<u8>,
    pub actions: Vec<Action>,
    pub action_bytes: Vec<u8>,
}

impl Snapshot {
    /// Build a separate kernel image. Never modify the capture whose digest
    /// the supervisor authorized.
    pub(crate) fn execution(&self, message: &umbra_core::SpawnDirectories) -> Result<Self> {
        if message.paths.is_empty() || message.paths.len() > MAX_ACTIONS {
            return Err(malformed());
        }
        let mut paths = message.paths.iter();
        let mut image = self.clone();
        image.action_bytes.truncate(8);
        image.actions.clear();
        let mut failed = false;
        for (index, action) in self.actions.iter().enumerate() {
            if image.actions.len() >= MAX_ACTIONS {
                return Err(malformed());
            }
            let start = 8 + index * ACTION_STRIDE;
            let record = &self.action_bytes[start..start + ACTION_STRIDE];
            let Action::Chdir(original) = action else {
                image.action_bytes.extend_from_slice(record);
                image.actions.push(action.clone());
                continue;
            };
            let path = paths.next().ok_or_else(malformed)?;
            if usize::from(path.index) != index
                || path.original != *original
                || i32_at(record, 0) != 5
                || path.target.contains(&0)
                || path.target.len() > MAX_ACTIONS * 1024
                || (failed && path.failure.is_some())
                || !matches!(path.failure, None | Some(2 | 13 | 20 | 62 | 63))
            {
                return Err(malformed());
            }
            failed |= path.failure.is_some();
            if (failed && !path.target.is_empty()) || (!failed && !path.target.starts_with(b"/")) {
                return Err(malformed());
            }
            // An empty CHDIR fails in this exact slot. Earlier descriptor
            // errors still win. Never execute a later caller path on failure.
            let mut remaining = path.target.as_slice();
            loop {
                if image.actions.len() >= MAX_ACTIONS {
                    return Err(malformed());
                }
                let (part, rest) = if remaining.len() >= 1024 {
                    let at = remaining[..1024]
                        .iter()
                        .rposition(|&b| b == b'/')
                        .filter(|&n| n > 0)
                        .ok_or_else(malformed)?;
                    (&remaining[..at], &remaining[at + 1..])
                } else {
                    (remaining, &[][..])
                };
                let mut next = [0; ACTION_STRIDE];
                next[..8].copy_from_slice(&record[..8]);
                next[8..8 + part.len()].copy_from_slice(part);
                image.action_bytes.extend_from_slice(&next);
                image.actions.push(Action::Chdir(part.to_vec()));
                if rest.is_empty() {
                    break;
                }
                remaining = rest;
            }
        }
        if paths.next().is_some() || failed == message.expected.is_some() {
            return Err(malformed());
        }
        let count = (image.actions.len() as i32).to_le_bytes();
        image.action_bytes[..4].copy_from_slice(&count);
        image.action_bytes[4..8].copy_from_slice(&count);
        image.backing_plan()?;
        Ok(image)
    }

    pub(crate) fn require_supported(&self) -> Result<()> {
        for action in &self.actions {
            if let Some(diagnostic) = action.unsupported_diagnostic() {
                return Err(unsupported(diagnostic));
            }
        }
        Ok(())
    }

    pub fn layout(&self) -> &'static Layout {
        self.layout
    }

    pub fn backing_plan(&self) -> Result<BackingPlan> {
        let plan = BackingPlan {
            allocation_bytes: self.layout.region_bytes,
            written_bytes: self.layout.region_bytes,
            attribute_storage: self.attributes.len(),
        };
        plan.validate(self.layout, self.action_bytes.len())?;
        Ok(plan)
    }

    /// Bind the immutable layout as well as canonical owned bytes.
    pub fn canonical_plan(&self) -> Result<Vec<u8>> {
        let mut result = b"umbra-spawn-layout-v1".to_vec();
        result.extend_from_slice(&(self.layout.id.len() as u64).to_le_bytes());
        result.extend_from_slice(self.layout.id.as_bytes());
        result.extend_from_slice(&self.backing(0)?);
        Ok(result)
    }

    pub fn backing(&self, address: u64) -> Result<Vec<u8>> {
        let plan = self.backing_plan()?;
        if address.checked_add(plan.allocation_bytes as u64).is_none() {
            return Err(malformed());
        }
        let layout = self.layout;
        let mut bytes = vec![0; plan.written_bytes];
        bytes[..8].copy_from_slice(&(layout.attribute_bytes as u64).to_le_bytes());
        bytes[8..16].copy_from_slice(&(address + layout.attribute_offset as u64).to_le_bytes());
        bytes[layout.attribute_offset..layout.attribute_offset + self.attributes.len()]
            .copy_from_slice(&self.attributes);
        if !self.action_bytes.is_empty() {
            bytes[16..24].copy_from_slice(&(self.action_bytes.len() as u64).to_le_bytes());
            bytes[24..32].copy_from_slice(&(address + layout.action_offset as u64).to_le_bytes());
            bytes[layout.action_offset..layout.action_offset + self.action_bytes.len()]
                .copy_from_slice(&self.action_bytes);
        }
        Ok(bytes)
    }

    /// Where the bytes after the actions start. Aligned for pointers, because
    /// the action offset, header and stride all are.
    fn free_tail(&self) -> usize {
        self.layout.action_offset + self.action_bytes.len()
    }

    /// The room for a child's environment, in a routed run with the current
    /// layout only.
    pub fn environment_room(&self, routed: bool) -> Option<usize> {
        (routed && self.layout.id == CURRENT.id)
            .then(|| self.layout.region_bytes - self.free_tail())
    }

    /// Put `vars` and their pointer table in the free tail of `backing` and
    /// return the table's address, or change nothing if they do not fit.
    pub fn add_environment(
        &self,
        backing: &mut [u8],
        address: u64,
        vars: &[Vec<u8>],
    ) -> Option<u64> {
        let table = self.free_tail();
        let mut text = table + 8 * (vars.len() + 1);
        if text + vars.iter().map(|var| var.len() + 1).sum::<usize>() > backing.len() {
            return None;
        }
        // The backing is zero here, so the terminators are already in place.
        for (index, var) in vars.iter().enumerate() {
            let slot = table + 8 * index;
            backing[slot..slot + 8].copy_from_slice(&(address + text as u64).to_le_bytes());
            backing[text..text + var.len()].copy_from_slice(var);
            text += var.len() + 1;
        }
        Some(address + table as u64)
    }
}

fn malformed() -> umbra_core::UmbraError {
    unsupported("spawn malformed packed descriptor")
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn i32_at(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(crate) fn baseline() -> [u8; ATTRIBUTE_BYTES] {
    let mut bytes = [0; ATTRIBUTE_BYTES];
    bytes[56] = 1;
    bytes[68..80].fill(0xff);
    bytes[112..128].fill(0xff);
    bytes
}

#[cfg(test)]
fn padding(offset: usize) -> bool {
    LEGACY.padding(offset)
}

/// `read` must either fill the entire requested buffer or return an error.
/// Structural checks precede semantic refusal, regardless of flag order.
#[cfg(test)]
pub(crate) fn decode(
    local_development: bool,
    layout: &'static Layout,
    descriptor: &[u8],
    read: impl FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<Snapshot> {
    decode_for_mode(local_development, false, layout, descriptor, read)
}

pub(crate) fn decode_for_mode(
    local: bool,
    routed_group: bool,
    layout: &'static Layout,
    descriptor: &[u8],
    mut read: impl FnMut(u64, &mut [u8]) -> Result<()>,
) -> Result<Snapshot> {
    if descriptor.len() != DESCRIPTOR_BYTES {
        return Err(malformed());
    }
    let mut pairs = [(0u64, 0u64); 9];
    for (index, pair) in pairs.iter_mut().enumerate() {
        *pair = (
            u64_at(descriptor, index * 16),
            u64_at(descriptor, index * 16 + 8),
        );
        if (pair.0 == 0) != (pair.1 == 0) || pair.1.checked_add(pair.0).is_none() {
            return Err(malformed());
        }
    }
    let mut attributes = layout.baseline();
    if pairs[0].0 != 0 {
        if pairs[0].0 != layout.attribute_bytes as u64 {
            return Err(malformed());
        }
        read(pairs[0].1, &mut attributes).map_err(|_| malformed())?;
    }
    let mut action_bytes = Vec::new();
    if pairs[1].0 != 0 {
        let size = usize::try_from(pairs[1].0).map_err(|_| malformed())?;
        if !(8 + ACTION_STRIDE..=8 + MAX_ACTIONS * ACTION_STRIDE).contains(&size) {
            return Err(malformed());
        }
        action_bytes.resize(size, 0);
        read(pairs[1].1, &mut action_bytes).map_err(|_| malformed())?;
        let allocated = i32_at(&action_bytes, 0);
        let count = i32_at(&action_bytes, 4);
        if count <= 0
            || count as usize > MAX_ACTIONS
            || allocated < count
            || size != 8 + count as usize * ACTION_STRIDE
        {
            return Err(malformed());
        }
        for record in action_bytes[8..].as_chunks::<ACTION_STRIDE>().0.iter() {
            let tag = i32_at(record, 0);
            let path = match tag {
                0 => Some(&record[14..]),
                5 if local || routed_group => Some(&record[8..1032]),
                5 => Some(&record[8..]),
                _ => None,
            };
            if path.is_some_and(|bytes| !bytes.contains(&0)) {
                return Err(malformed());
            }
        }
    }
    if pairs[2..].iter().any(|pair| pair.0 != 0)
        || attributes[layout.kernel_prefix..]
            .iter()
            .any(|byte| *byte != 0)
    {
        return Err(unsupported("spawn unsupported extension"));
    }
    if layout.id == CURRENT.id && attributes[2..4] != [0, 0] {
        return Err(unsupported("spawn unsupported attribute field 2"));
    }
    let flags = u16::from_le_bytes(attributes[..2].try_into().unwrap());
    let admitted_flags = if local || routed_group {
        0x0400 | 0x0002
    } else {
        0
    };
    for (bit, name) in [
        (0x0040, "SETEXEC"),
        (0x0080, "START_SUSPENDED"),
        (0x0400, "SETSID"),
        (0x0002, "SETPGROUP"),
        (0x0001, "RESETIDS"),
    ] {
        if routed_group && bit == 0x0400 && flags & 0x4400 == 0x4400 {
            return Err(unsupported("spawn unsupported combination 0x4000 with new-session flag (0x0400) before group and file actions"));
        }
        if flags & bit & !admitted_flags != 0 {
            return Err(unsupported(format!("spawn unsupported attribute {name}")));
        }
    }
    let unknown = flags & !(admitted_flags | 0x0004 | 0x0008 | 0x4000);
    if unknown != 0 {
        return Err(unsupported(format!(
            "spawn unsupported attribute {:#06x}",
            1u16 << unknown.trailing_zeros()
        )));
    }
    let defaults = layout.baseline();
    for offset in 16..layout.attribute_bytes {
        if !layout.padding(offset) && attributes[offset] != defaults[offset] {
            return Err(unsupported(format!(
                "spawn unsupported attribute field {offset}"
            )));
        }
    }
    for (offset, byte) in attributes.iter_mut().enumerate() {
        if layout.padding(offset) {
            *byte = 0;
        }
    }
    attributes[..2].copy_from_slice(&(flags | 0x0080).to_le_bytes());
    let mut actions = Vec::new();
    if !action_bytes.is_empty() {
        for record in action_bytes[8..]
            .as_chunks_mut::<ACTION_STRIDE>()
            .0
            .iter_mut()
        {
            let tag = i32_at(record, 0);
            let fd = i32_at(record, 4);
            if (local || routed_group) && tag == 5 {
                let end = 8 + record[8..1032]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(malformed)?;
                actions.push(Action::Chdir(record[8..end].to_vec()));
                record[end..].fill(0);
                continue;
            }
            actions.push(match tag {
                1 => Action::Close(fd),
                2 => Action::Dup2(fd, i32_at(record, 8)),
                3 => Action::Inherit(fd),
                other => Action::Unsupported(other),
            });
            // Do not expose unused union backing or allocator slop.
            record[if tag == 2 { 12 } else { 8 }..].fill(0);
        }
        let count = actions.len() as i32;
        action_bytes[..4].copy_from_slice(&count.to_le_bytes());
    }
    Ok(Snapshot {
        layout,
        attributes,
        actions,
        action_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgroup_policy_answers() {
        use umbra_core::PersistencePolicy::{LocalDevelopment as L, NfsClientFsync as N};
        let mut errors = Vec::new();
        for layout in [&LEGACY, &CURRENT] {
            for (policy, routing, mask) in [
                (N, false, 0),
                (L, true, 0),
                (L, false, 0x402),
                (N, true, 0x402),
            ] {
                let local = local_development(policy, routing);
                for (flags, field) in [
                    (2u16, None),
                    (0x400, None),
                    (0x404, None),
                    (0x4004, None),
                    (0x4400, None),
                    (0x4404, None),
                    (0x440e, None),
                    (0x4440, None),
                    (0x4480, None),
                    (0x4401, None),
                    (0x4400, Some(layout.kernel_prefix)),
                    (0x400e, None),
                    (0x402, None),
                    (0x42, None),
                    (0x82, None),
                    (3, None),
                    (0x12, None),
                    (2, Some(16)),
                    (2, Some(layout.kernel_prefix)),
                ] {
                    let mut b = layout.baseline();
                    b[..2].copy_from_slice(&flags.to_le_bytes());
                    b[12..16].copy_from_slice(&123i32.to_le_bytes());
                    if let Some(i) = field {
                        b[i] ^= 1;
                    }
                    let mut d = [0; DESCRIPTOR_BYTES];
                    d[..8].copy_from_slice(&(b.len() as u64).to_le_bytes());
                    d[8..16].copy_from_slice(&4096u64.to_le_bytes());
                    let got = decode_for_mode(
                        local,
                        routed_group(policy, routing),
                        layout,
                        &d,
                        |_, out| {
                            out.copy_from_slice(&b);
                            Ok(())
                        },
                    );
                    let expected = if field == Some(layout.kernel_prefix) {
                        "extension"
                    } else if flags & 64 != 0 {
                        "SETEXEC"
                    } else if flags & 128 != 0 {
                        "START_SUSPENDED"
                    } else if flags & 1024 != 0 && mask & 1024 == 0 {
                        "SETSID"
                    } else if routed_group(policy, routing) && flags & 0x4400 == 0x4400 {
                        "unsupported combination 0x4000 with new-session flag (0x0400) before group and file actions"
                    } else if mask == 0 && flags & 2 != 0 {
                        "SETPGROUP"
                    } else if flags & 1 != 0 {
                        "RESETIDS"
                    } else if flags & 16 != 0 {
                        "0x0010"
                    } else if field.is_some() {
                        "field 16"
                    } else {
                        "ok"
                    };
                    let answer = match got {
                        Ok(snapshot) => {
                            b[..2].copy_from_slice(&(flags | 128).to_le_bytes());
                            assert_eq!(snapshot.attributes, b);
                            "ok".to_owned()
                        }
                        Err(e) => e.to_string(),
                    };
                    println!(
                        "routed: {} {policy:?} {routing} {flags:x} {field:?} {answer}",
                        layout.id
                    );
                    if !answer.contains(expected) {
                        errors.push((expected, answer));
                    }
                }
            }
        }
        assert!(errors.is_empty(), "{errors:?}");
    }
    fn group_request(
        layout: &'static Layout,
        local: bool,
        flags: u16,
        group: i32,
        field: Option<usize>,
    ) -> Result<Snapshot> {
        mode_request(false, layout, local, flags, group, field)
    }
    fn mode_request(
        routed: bool,
        layout: &'static Layout,
        local: bool,
        flags: u16,
        group: i32,
        field: Option<usize>,
    ) -> Result<Snapshot> {
        let mut bytes = layout.baseline();
        bytes[..2].copy_from_slice(&flags.to_le_bytes());
        bytes[12..16].copy_from_slice(&group.to_le_bytes());
        if let Some(offset) = field {
            bytes[offset] ^= 1;
        }
        let mut descriptor = [0; DESCRIPTOR_BYTES];
        descriptor[..8].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        decode_for_mode(local, routed, layout, &descriptor, |address, out| {
            assert_eq!(address, 4096);
            out.copy_from_slice(&bytes);
            Ok(())
        })
    }

    #[test]
    fn pgroup_local_bytes() {
        for layout in [&LEGACY, &CURRENT] {
            for (flags, group) in [(0, 123), (2, 0), (2, 123), (0x400e, 123)] {
                let snapshot = group_request(layout, true, flags, group, None).unwrap();
                let mut expected = layout.baseline();
                expected[..2].copy_from_slice(&(flags | 0x0080).to_le_bytes());
                expected[12..16].copy_from_slice(&group.to_le_bytes());
                assert_eq!(snapshot.attributes, expected);
            }
        }
    }

    #[test]
    fn pgroup_env_layout() {
        use umbra_core::PersistencePolicy::{LocalDevelopment, NfsClientFsync};
        for layout in [&LEGACY, &CURRENT] {
            for (policy, interpose) in [
                (LocalDevelopment, false),
                (LocalDevelopment, true),
                (NfsClientFsync, false),
                (NfsClientFsync, true),
            ] {
                let routed = routed_group(policy, interpose);
                let local = local_development(policy, interpose);
                let snapshot = mode_request(routed, layout, local, 0x4004, 0, None).unwrap();
                let room = snapshot.environment_room(routed);
                println!("routed: {} {policy:?} {interpose} {room:?}", layout.id);
                let gets_entry = layout == &CURRENT && routed;
                assert_eq!(room, gets_entry.then_some(REGION_BYTES - ACTION_OFFSET));
            }
        }
        println!("routed: spawn-env-layout checked=1");
    }

    #[test]
    fn pgroup_env_bounds() {
        let base = 0x100000;
        for count in [4, MAX_ACTIONS] {
            let mut snapshot = actions(&action_plan(&vec![(2, 4, 1); count])).unwrap();
            snapshot.layout = &CURRENT;
            let plain = snapshot.backing(base).unwrap();
            let table = ACTION_OFFSET + 8 + count * ACTION_STRIDE;
            let room = snapshot.environment_room(true).unwrap();
            assert_eq!(room, REGION_BYTES - table);
            // Three pointers and two terminators; the second entry fills up.
            let first = b"A=b=c".to_vec();
            let exact = room - 3 * 8 - 2 - first.len();
            for (len, fits) in [(exact - 1, true), (exact, true), (exact + 1, false)] {
                let vars = [first.clone(), vec![b'x'; len]];
                let mut backing = plain.clone();
                let list = snapshot.add_environment(&mut backing, base, &vars);
                println!("routed: actions={count} length={len} list={list:?}");
                assert_eq!(list, fits.then_some(base + table as u64));
                if !fits {
                    assert_eq!(backing, plain);
                    continue;
                }
                assert_eq!(backing.len(), REGION_BYTES);
                assert_eq!(backing[..table], plain[..table]);
                for (index, var) in vars.iter().enumerate() {
                    let at = (u64_at(&backing, table + 8 * index) - base) as usize;
                    assert_eq!(&backing[at..at + var.len()], var);
                    assert_eq!(backing[at + var.len()], 0);
                }
                assert_eq!(u64_at(&backing, table + 16), 0);
            }
        }
        println!("routed: spawn-env-bounds checked=1");
    }

    #[test]
    fn session_local_flags() {
        use umbra_core::PersistencePolicy::{LocalDevelopment, NfsClientFsync};
        for layout in [&LEGACY, &CURRENT] {
            for (policy, interpose, admitted) in [
                (NfsClientFsync, true, true),
                (NfsClientFsync, false, false),
                (LocalDevelopment, true, false),
                (LocalDevelopment, false, true),
            ] {
                for flags in [0x0400, 0x0404, 0x0402, 0x440e] {
                    let routed = routed_group(policy, interpose);
                    let result = mode_request(
                        routed,
                        layout,
                        local_development(policy, interpose),
                        flags,
                        123,
                        None,
                    );
                    println!(
                        "routed: {policy:?} interpose={interpose} flags={flags:#06x} {:?}",
                        result.as_ref().map(|_| ())
                    );
                    if routed && flags == 0x440e {
                        assert!(result.unwrap_err().to_string().contains("unsupported combination 0x4000 with new-session flag (0x0400) before group and file actions"));
                    } else if admitted {
                        let mut expected = layout.baseline();
                        expected[..2].copy_from_slice(&(flags | 0x0080).to_le_bytes());
                        expected[12..16].copy_from_slice(&123i32.to_le_bytes());
                        assert_eq!(result.unwrap().attributes, expected);
                    } else {
                        assert!(result.unwrap_err().to_string().contains("attribute SETSID"));
                    }
                }
            }
        }
    }

    #[test]
    fn session_refusal_order() {
        for layout in [&LEGACY, &CURRENT] {
            for (local, routed) in [(false, false), (true, false), (false, true)] {
                for (flags, field, answer) in [
                    (0x0402, Some(layout.kernel_prefix), "extension"),
                    (0x0440, None, "attribute SETEXEC"),
                    (0x0480, None, "attribute START_SUSPENDED"),
                    (
                        0x0403,
                        None,
                        if local || routed {
                            "attribute RESETIDS"
                        } else {
                            "attribute SETSID"
                        },
                    ),
                    (
                        0x2400,
                        None,
                        if local || routed {
                            "attribute 0x2000"
                        } else {
                            "attribute SETSID"
                        },
                    ),
                    (
                        0x0400,
                        Some(16),
                        if local || routed {
                            "attribute field 16"
                        } else {
                            "attribute SETSID"
                        },
                    ),
                ] {
                    let result = mode_request(routed, layout, local, flags, 123, field);
                    println!(
                        "routed: local={local} routing={routed} flags={flags:#06x} {:?}",
                        result.as_ref().map(|_| ())
                    );
                    assert_eq!(
                        result.unwrap_err().to_string(),
                        unsupported(format!("spawn unsupported {answer}")).to_string()
                    );
                }
            }
        }
    }

    #[test]
    fn pgroup_mode_matrix() {
        for layout in [&LEGACY, &CURRENT] {
            for local in [false, true] {
                for (flags, field, answer) in [
                    (0x0042, None, "attribute SETEXEC"),
                    (0x0082, None, "attribute START_SUSPENDED"),
                    (0x0002, Some(layout.kernel_prefix), "extension"),
                    (
                        0x0003,
                        None,
                        if local {
                            "attribute RESETIDS"
                        } else {
                            "attribute SETPGROUP"
                        },
                    ),
                    (
                        0x0012,
                        None,
                        if local {
                            "attribute 0x0010"
                        } else {
                            "attribute SETPGROUP"
                        },
                    ),
                    (
                        0x0002,
                        Some(16),
                        if local {
                            "attribute field 16"
                        } else {
                            "attribute SETPGROUP"
                        },
                    ),
                ] {
                    let error = group_request(layout, local, flags, 123, field).unwrap_err();
                    assert_eq!(
                        error.to_string(),
                        unsupported(format!("spawn unsupported {answer}")).to_string()
                    );
                }
            }
            let mounted = group_request(layout, false, 2, 0, None).unwrap_err();
            assert_eq!(
                mounted.to_string(),
                unsupported("spawn unsupported attribute SETPGROUP").to_string()
            );
        }
    }

    #[test]
    fn f247_current_semantic_bytes_and_extension_fences() {
        for offset in 16..256 {
            let mut bytes = CURRENT.baseline();
            bytes[offset] ^= 1;
            let mut descriptor = [0u8; 144];
            descriptor[..8].copy_from_slice(&256u64.to_le_bytes());
            descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
            let error = decode(false, &CURRENT, &descriptor, |address, output| {
                assert_eq!(address, 4096);
                output.copy_from_slice(&bytes);
                Ok(())
            })
            .expect_err("every current semantic or zero-required byte must refuse");
            let expected = if offset >= 200 {
                "spawn unsupported extension".to_owned()
            } else {
                format!("spawn unsupported attribute field {offset}")
            };
            assert!(
                error.to_string().contains(&expected),
                "byte {offset}: {error}"
            );
        }
        for pair in 2..9 {
            let mut descriptor = [0u8; 144];
            descriptor[pair * 16..pair * 16 + 8].copy_from_slice(&16u64.to_le_bytes());
            descriptor[pair * 16 + 8..pair * 16 + 16].copy_from_slice(&0x5000u64.to_le_bytes());
            let error = decode(false, &CURRENT, &descriptor, |_, _| {
                panic!("extension read")
            })
            .unwrap_err();
            assert!(error.to_string().contains("spawn unsupported extension"));
        }
    }

    #[test]
    fn f247_extension_fence_independent_of_semantic_padding() {
        // A synthetic descriptor puts a legacy padding byte in the extension
        // range. The semantic loop permits it; the extension fence must refuse.
        static SYNTHETIC: Layout = Layout {
            kernel_prefix: 169,
            ..LEGACY
        };
        let mut bytes = SYNTHETIC.baseline();
        bytes[169] = 1;
        let mut descriptor = [0u8; 144];
        descriptor[..8].copy_from_slice(&248u64.to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        let error = decode(false, &SYNTHETIC, &descriptor, |_, output| {
            output.copy_from_slice(&bytes);
            Ok(())
        })
        .expect_err("extension must refuse independently of semantic padding");
        assert!(error.to_string().contains("spawn unsupported extension"));
    }

    #[test]
    fn f247_production_backing_rejects_short_prefix() {
        for layout in [&LEGACY, &CURRENT] {
            let mut plan = BackingPlan {
                allocation_bytes: layout.region_bytes,
                written_bytes: layout.region_bytes,
                attribute_storage: layout.kernel_prefix - 1,
            };
            assert!(plan.validate(layout, 0).is_err());
            plan.attribute_storage = layout.kernel_prefix;
            assert!(plan.validate(layout, 0).is_ok());
            plan.written_bytes = layout.attribute_offset + layout.kernel_prefix - 1;
            assert!(plan.validate(layout, 0).is_err());
            plan.written_bytes = layout.region_bytes;
            plan.allocation_bytes = layout.attribute_offset + layout.kernel_prefix - 1;
            assert!(plan.validate(layout, 0).is_err());
        }
    }

    #[test]
    fn f247_production_backing_preserves_required_prefix() {
        for (layout, expected_prefix, expected_length) in
            [(&LEGACY, 192, 248), (&CURRENT, 200, 256)]
        {
            let snapshot =
                decode(false, layout, &[0; 144], |_, _| panic!("null pointers")).unwrap();
            let plan = snapshot.backing_plan().unwrap();
            let bytes = snapshot.backing(0x1000).unwrap();
            assert_eq!(layout.kernel_prefix, expected_prefix);
            assert_eq!(plan.attribute_storage, expected_length);
            assert_eq!(bytes.len(), 81920);
            assert_eq!(u64_at(&bytes, 0), expected_length as u64);
            assert_eq!(u64_at(&bytes, 8), 0x1000 + 144);
            let mut expected = layout.baseline();
            expected[0] = 0x80; // Existing internal START_SUSPENDED normalization.
            assert_eq!(&bytes[144..144 + expected_length], expected);
            assert!(snapshot.backing(u64::MAX - 100).is_err());
        }
    }

    thread_local! {
        static SYNTHETIC_SELECTION: std::cell::Cell<&'static Layout> =
            const { std::cell::Cell::new(&LEGACY) };
    }

    #[test]
    fn f247_concurrent_snapshots_retain_layout() {
        let old = decode(false, &LEGACY, &[0; 144], |_, _| panic!("null")).unwrap();
        let current = decode(false, &CURRENT, &[0; 144], |_, _| panic!("null")).unwrap();
        for address in [0, 0x1000, 0x2000] {
            SYNTHETIC_SELECTION.set(&CURRENT);
            assert_eq!(u64_at(&old.backing(address).unwrap(), 0), 248);
            SYNTHETIC_SELECTION.set(&LEGACY);
            assert_eq!(u64_at(&current.backing(address).unwrap(), 0), 256);
            assert_eq!(old.layout().id, LEGACY.id);
            assert_eq!(current.layout().id, CURRENT.id);
        }
    }

    #[test]
    fn f247_different_layouts_bind_distinct_plans() {
        static ALTERNATE: Layout = Layout {
            id: "synthetic-distinct-revision",
            ..LEGACY
        };
        let old = decode(false, &LEGACY, &[0; 144], |_, _| panic!("null")).unwrap();
        let other = decode(false, &ALTERNATE, &[0; 144], |_, _| panic!("null")).unwrap();
        assert_eq!(old.backing(0).unwrap(), other.backing(0).unwrap());
        assert_ne!(
            old.canonical_plan().unwrap(),
            other.canonical_plan().unwrap()
        );
    }

    /// Published xnu-12377.121.6 spawn_internal.h:262 places the
    /// conclave memory limit here. It must never be discarded as padding.
    #[test]
    fn f247_legacy_conclave_limit_is_semantic() {
        let mut bytes = baseline();
        bytes[188..192].copy_from_slice(&11u32.to_le_bytes());
        let result = attributes(&bytes);
        assert!(
            result.is_err(),
            "nondefault conclave memory limit was silently erased"
        );
    }

    /// Synthetic initialized 26B131 attributes: no installed-library reads
    /// and no traced task are required to exercise the packed decoder.
    #[test]
    fn f247_current_attribute_allocation_decodes() {
        let mut bytes = [0u8; 256];
        bytes[56] = 1;
        bytes[68..80].fill(0xff);
        bytes[112..128].fill(0xff);
        let mut descriptor = [0u8; 144];
        descriptor[..8].copy_from_slice(&256u64.to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        let result = decode(false, &CURRENT, &descriptor, |address, output| {
            assert_eq!(address, 4096);
            assert_eq!(output.len(), bytes.len());
            output.copy_from_slice(&bytes);
            Ok(())
        });
        assert!(
            result.is_ok(),
            "initialized current-profile bytes must decode: {result:?}"
        );
    }

    fn attributes(bytes: &[u8; ATTRIBUTE_BYTES]) -> Result<Snapshot> {
        let mut descriptor = [0; DESCRIPTOR_BYTES];
        descriptor[..8].copy_from_slice(&(ATTRIBUTE_BYTES as u64).to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        decode(false, &LEGACY, &descriptor, |address, output| {
            assert_eq!(address, 4096);
            output.copy_from_slice(bytes);
            Ok(())
        })
    }

    #[test]
    fn unsupported_semantic_bytes_refuse_and_padding_is_normalized() {
        for offset in 16..ATTRIBUTE_BYTES {
            let mut bytes = baseline();
            bytes[offset] ^= 1;
            let result = attributes(&bytes);
            if padding(offset) {
                assert_eq!(result.unwrap().attributes[offset], 0);
            } else {
                assert!(result.is_err(), "semantic byte {offset}");
            }
        }
    }

    #[test]
    fn signal_fields_are_preserved_and_internal_suspension_is_added() {
        let mut bytes = baseline();
        bytes[..2].copy_from_slice(&0x400cu16.to_le_bytes());
        bytes[4..16].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let decoded = attributes(&bytes).unwrap();
        assert_eq!(&decoded.attributes[4..16], &bytes[4..16]);
        assert_eq!(&decoded.attributes[..2], &0x408cu16.to_le_bytes());
    }

    #[test]
    fn setsid_wins_over_setpgroup_and_malformed_wins_over_flags() {
        let mut bytes = baseline();
        bytes[..2].copy_from_slice(&0x0402u16.to_le_bytes());
        assert!(attributes(&bytes)
            .unwrap_err()
            .to_string()
            .contains("attribute SETSID"));
        let mut descriptor = [0; DESCRIPTOR_BYTES];
        descriptor[..8].copy_from_slice(&247u64.to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        assert!(
            decode(false, &LEGACY, &descriptor, |_, _| panic!("must not read"))
                .unwrap_err()
                .to_string()
                .contains("malformed packed descriptor")
        );
    }

    #[test]
    fn profile_requires_every_identity_and_successful_queries() {
        let expected = Profile::qualified();
        Profile::admit(Some(&expected)).unwrap();
        assert!(Profile::admit(None).is_err());
        for field in 0..6 {
            let mut observed = expected.clone();
            match field {
                0 => observed.architecture.push('?'),
                1 => observed.product_version.push('?'),
                2 => observed.build.push('?'),
                3 => observed.release.push('?'),
                4 => observed.kernel.push('?'),
                5 => observed.image_uuid[0] ^= 1,
                _ => unreachable!(),
            }
            assert!(
                Profile::admit(Some(&observed))
                    .unwrap_err()
                    .to_string()
                    .contains("spawn ABI profile mismatch"),
                "field {field}"
            );
        }
    }

    fn action_plan(records: &[(i32, i32, i32)]) -> Vec<u8> {
        let mut bytes = vec![0; 8 + records.len() * ACTION_STRIDE];
        bytes[..4].copy_from_slice(&(records.len() as i32).to_le_bytes());
        bytes[4..8].copy_from_slice(&(records.len() as i32).to_le_bytes());
        for (record, (tag, source, destination)) in bytes[8..]
            .as_chunks_mut::<ACTION_STRIDE>()
            .0
            .iter_mut()
            .zip(records)
        {
            record[..4].copy_from_slice(&tag.to_le_bytes());
            record[4..8].copy_from_slice(&source.to_le_bytes());
            record[8..12].copy_from_slice(&destination.to_le_bytes());
        }
        bytes
    }

    fn actions(bytes: &[u8]) -> Result<Snapshot> {
        mode_actions(false, bytes)
    }

    fn mode_actions(local: bool, bytes: &[u8]) -> Result<Snapshot> {
        policy_actions(local, false, bytes)
    }

    fn policy_actions(local: bool, routed: bool, bytes: &[u8]) -> Result<Snapshot> {
        let mut descriptor = [0; DESCRIPTOR_BYTES];
        descriptor[16..24].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        descriptor[24..32].copy_from_slice(&8192u64.to_le_bytes());
        decode_for_mode(local, routed, &LEGACY, &descriptor, |address, output| {
            assert_eq!(address, 8192);
            output.copy_from_slice(bytes);
            Ok(())
        })
    }

    #[test]
    fn chdir_bytes_and_digest() {
        let mut bytes = action_plan(&[(5, 0, 0)]);
        bytes[16..20].copy_from_slice(b"src\0");
        let capture = |input: &[u8]| mode_actions(true, input).unwrap().canonical_plan().unwrap();
        let original = capture(&bytes);
        bytes[20..].fill(0xaa);
        assert_eq!(original, capture(&bytes));
        bytes[16] = b'S';
        assert_ne!(original, capture(&bytes));
    }

    #[test]
    fn chdir_execution_boundary() {
        use umbra_core::{
            SpawnAuthorization, SpawnDirectories, SpawnPath, SpawnToken, TaskId, TaskIdentity,
            ThreadId,
        };
        let task = TaskIdentity {
            native_id: 1,
            generation: 1,
        };
        let authorization = SpawnAuthorization {
            token: SpawnToken {
                parent: TaskId(task),
                thread: ThreadId(task),
                run_generation: 1,
                exec_generation: 0,
                sequence: 1,
            },
            digest: [1; 32],
            table_generation: 1,
        };
        let mut message = SpawnDirectories {
            authorization,
            expected: Some([1; 16]),
            paths: vec![SpawnPath {
                index: 0,
                original: b"x".to_vec(),
                target: format!("/{}", "a/".repeat(550)).into_bytes(),
                failure: None,
            }],
        };
        message.paths[0].target.push(b'b');
        let capture = |count| {
            let mut records = vec![(1, 3, 0); count];
            records[0] = (5, 0, 120);
            mode_actions(true, &action_plan(&records)).unwrap()
        };
        let snapshot = capture(63);
        let before = snapshot.canonical_plan().unwrap();
        let image = snapshot.execution(&message).unwrap();
        assert_eq!(image.actions.len(), 64);
        assert_eq!(image.actions[2], Action::Close(3));
        assert_eq!(before, snapshot.canonical_plan().unwrap());
        assert!(capture(64).execution(&message).is_err());
        let entry = message.paths[0].clone();
        message.paths.push(entry.clone());
        assert!(snapshot.execution(&message).is_err());
        message.paths.clear();
        assert!(snapshot.execution(&message).is_err());
        for bad in [
            SpawnPath {
                index: 1,
                ..entry.clone()
            },
            SpawnPath {
                original: vec![],
                ..entry.clone()
            },
            SpawnPath {
                target: b"/a\0b".to_vec(),
                ..entry
            },
        ] {
            message.paths = vec![bad];
            assert!(snapshot.execution(&message).is_err());
        }
    }

    #[test]
    fn chdir_mode_matrix() {
        use umbra_core::PersistencePolicy::{LocalDevelopment, NfsClientFsync};
        let mut bytes = action_plan(&[(5, 0, 0)]);
        bytes[16..1039].fill(b'x');
        for (policy, interpose, admitted) in [
            (LocalDevelopment, false, true),
            (LocalDevelopment, true, false),
            (NfsClientFsync, false, false),
            (NfsClientFsync, true, true),
        ] {
            let decoded = policy_actions(
                local_development(policy, interpose),
                routed_group(policy, interpose),
                &bytes,
            )
            .unwrap();
            assert_eq!(
                decoded.actions,
                [if admitted {
                    Action::Chdir(vec![b'x'; 1023])
                } else {
                    Action::Unsupported(5)
                }]
            );
        }
        bytes[1039] = b'x';
        assert!(policy_actions(false, true, &bytes).is_err());
    }

    #[test]
    fn chdir_local_capacity() {
        let bytes = action_plan(&[(5, 0, 120); MAX_ACTIONS]);
        assert_eq!(
            mode_actions(true, &bytes).unwrap().actions,
            vec![Action::Chdir(b"x".to_vec()); MAX_ACTIONS]
        );
        assert!(mode_actions(true, &action_plan(&[(5, 0, 120); MAX_ACTIONS + 1])).is_err());
    }

    #[test]
    fn chdir_routed_refusal() {
        let mut bytes = action_plan(&[(5, 0, 0)]);
        bytes[16..1040].fill(b'x');
        assert!(mode_actions(true, &bytes).is_err());
        assert_eq!(actions(&bytes).unwrap().actions, [Action::Unsupported(5)]);
        bytes[1039] = 0;
        assert_eq!(
            mode_actions(true, &bytes).unwrap().actions,
            [Action::Chdir(vec![b'x'; 1023])]
        );
        bytes[16..].fill(1);
        assert!(actions(&bytes).is_err());
        assert!(mode_actions(true, &bytes).is_err());
    }

    #[test]
    fn ordered_kernel_actions_preserve_operands_and_clear_union_slop() {
        let mut bytes = action_plan(&[(1, 3, 0), (2, 4, 3), (3, 3, 0), (2, 7, 7)]);
        for record in bytes[8..].as_chunks_mut::<ACTION_STRIDE>().0.iter_mut() {
            record[12..].fill(0xaa);
        }
        let snapshot = actions(&bytes).unwrap();
        assert_eq!(
            snapshot.actions,
            vec![
                Action::Close(3),
                Action::Dup2(4, 3),
                Action::Inherit(3),
                Action::Dup2(7, 7),
            ]
        );
        for record in snapshot.action_bytes[8..]
            .as_chunks::<ACTION_STRIDE>()
            .0
            .iter()
        {
            assert!(record[12..].iter().all(|byte| *byte == 0));
        }
        // Negative fds are kernel error operands, not structural errors.
        assert_eq!(
            actions(&action_plan(&[(2, -1, 3)])).unwrap().actions,
            vec![Action::Dup2(-1, 3)]
        );
    }

    #[test]
    fn malformed_action_counts_and_sizes_refuse_before_semantics() {
        let valid = action_plan(&[(1, 3, 0)]);
        for (offset, value) in [(0, 0i32), (4, 0), (4, -1), (4, 65), (4, 2)] {
            let mut bytes = valid.clone();
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(actions(&bytes)
                .unwrap_err()
                .to_string()
                .contains("malformed packed descriptor"));
        }
        let mut truncated = valid.clone();
        truncated.pop();
        assert!(actions(&truncated).is_err());
        assert!(actions(&action_plan(&vec![(1, 3, 0); 64])).is_ok());
        assert!(actions(&action_plan(&vec![(1, 3, 0); 65])).is_err());
        const { assert!(ACTION_OFFSET + 8 + MAX_ACTIONS * ACTION_STRIDE <= REGION_BYTES) };
        const { assert!(144 + ATTRIBUTE_BYTES <= 400) };
        const { assert!(192 <= ATTRIBUTE_BYTES) }; // Kernel prefix has full backing.
    }

    #[test]
    fn late_unsupported_action_refuses_the_complete_plan() {
        for (tag, diagnostic) in [
            (0, "OPEN"),
            (4, "FILEPORT_DUP2"),
            (5, "CHDIR"),
            (6, "FCHDIR"),
            (99, "99"),
        ] {
            let bytes = action_plan(&[(2, 4, 1), (tag, 3, 0)]);
            assert!(actions(&bytes)
                .unwrap()
                .require_supported()
                .unwrap_err()
                .to_string()
                .contains(&format!("spawn unsupported action {diagnostic}")));
        }
    }

    #[test]
    fn inconsistent_pairs_overflow_and_failed_reads_are_malformed() {
        for (size, pointer) in [(248u64, 0u64), (0, 4096), (248, u64::MAX - 4)] {
            let mut descriptor = [0; DESCRIPTOR_BYTES];
            descriptor[..8].copy_from_slice(&size.to_le_bytes());
            descriptor[8..16].copy_from_slice(&pointer.to_le_bytes());
            assert!(decode(false, &LEGACY, &descriptor, |_, _| panic!(
                "invalid pair read"
            ))
            .unwrap_err()
            .to_string()
            .contains("malformed packed descriptor"));
        }
        let mut descriptor = [0; DESCRIPTOR_BYTES];
        descriptor[..8].copy_from_slice(&248u64.to_le_bytes());
        descriptor[8..16].copy_from_slice(&4096u64.to_le_bytes());
        assert!(decode(false, &LEGACY, &descriptor, |_, _| Err(crate::error(
            "read", "short"
        )))
        .unwrap_err()
        .to_string()
        .contains("malformed packed descriptor"));
    }

    #[test]
    fn extension_pointers_are_refused_without_dereferencing_them() {
        for pair in 2..9 {
            let mut descriptor = [0; DESCRIPTOR_BYTES];
            descriptor[pair * 16..pair * 16 + 8].copy_from_slice(&16u64.to_le_bytes());
            descriptor[pair * 16 + 8..pair * 16 + 16].copy_from_slice(&0x5000u64.to_le_bytes());
            assert!(decode(false, &LEGACY, &descriptor, |_, _| panic!(
                "extension must not be read"
            ))
            .unwrap_err()
            .to_string()
            .contains("spawn unsupported extension"));
        }
    }

    #[test]
    fn backing_contains_all_kernel_reads_and_only_owned_pointers() {
        let snapshot = actions(&action_plan(&[(2, 4, 1)])).unwrap();
        let base = 0x100000;
        let backing = snapshot.backing(base).unwrap();
        assert_eq!(backing.len(), REGION_BYTES);
        assert_eq!(u64_at(&backing, 0), ATTRIBUTE_BYTES as u64);
        assert_eq!(u64_at(&backing, 8), base + 144);
        assert_eq!(u64_at(&backing, 24), base + ACTION_OFFSET as u64);
        assert_eq!(&backing[144..392], &snapshot.attributes);
        assert!(backing[32..144].iter().all(|byte| *byte == 0));
        assert!(backing[392..416].iter().all(|byte| *byte == 0));
        assert!(snapshot
            .backing(u64::MAX - REGION_BYTES as u64 + 1)
            .is_err());
    }
}
