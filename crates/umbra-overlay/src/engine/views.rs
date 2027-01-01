//! Views: the local files that programs map in place of a routed file the run changed.
//!
//! From the moment a file has a view, its size and every read of it come from the view.
//! A change goes to the store first, then to the view, then to the bytes noted as sent.
//!
//! Umbra keeps the names of these files and opens one only for a use: a run can map more
//! files than a process may have open.
use super::*;
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The local side of every mapped file of a run.
#[derive(Default)]
pub(super) struct Views {
    /// The run's own folder for views. Created at the first use.
    folder: Option<PathBuf>,
    created: bool,
    next: u64,
    /// By the name in the store. A file with several names never gets one.
    files: BTreeMap<Vec<u8>, View>,
    /// The first change of a file whose unchanged host bytes programs map.
    wanted: Option<Wanted>,
    /// Unchanged host files that programs are mapping: lent, and not reported yet. A
    /// program has one at most, because only the thread that maps runs in it.
    loans: BTreeMap<TaskId, Loan>,
    /// A record names files whose stores no record settled.
    open: bool,
}

struct Wanted {
    path: StoragePath,
    object: ObjectId,
    name: PathBuf,
}

struct Loan {
    object: ObjectId,
    shared: bool,
}

/// One local file with the run's bytes. Programs map it.
struct View {
    name: PathBuf,
    /// Set when a program can store to it through a mapping.
    due: Option<Sent>,
}

/// What the store has of a file that programs can change without a call.
struct Sent {
    /// The run's own file in the store.
    object: ObjectId,
    bytes: PathBuf,
    /// Starts of the pieces sent since the last flush.
    unflushed: BTreeSet<u64>,
    /// Starts of the pieces that a failed flush may have lost. Each is sent again.
    lost: BTreeSet<u64>,
}

/// Why no local copy could be made.
enum NoCopy {
    Room(UmbraError),
    Failed(UmbraError),
}
impl NoCopy {
    fn reason(self) -> UmbraError {
        match self {
            Self::Room(reason) | Self::Failed(reason) => reason,
        }
    }
}
impl From<UmbraError> for NoCopy {
    fn from(e: UmbraError) -> Self {
        Self::Failed(e)
    }
}

#[cfg(test)]
thread_local! {
    /// The call that makes an entry on the run's volume and fails, and its errno.
    pub(super) static FAILS: std::cell::Cell<(&'static str, i32)> =
        const { std::cell::Cell::new(("", 0)) };
}
/// Make one of the run's own files or folders.
fn made<T>(what: &str, make: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(test)]
    if FAILS.get().0 == what {
        return Err(std::io::Error::from_raw_os_error(FAILS.get().1));
    }
    let _ = what;
    make()
}

fn failed(e: std::io::Error) -> UmbraError {
    error(ErrorKind::Io, &format!("local copy of a mapped file: {e}"))
}

/// One of the run's own files, for one use.
fn open(name: &Path) -> Result<File> {
    let file = File::options().read(true).write(true).open(name);
    file.map_err(failed)
}

impl View {
    /// The files that follow each change the store took.
    fn files(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.name).chain(self.due.as_ref().map(|sent| &sent.bytes))
    }
}

impl Views {
    /// The run's folder.
    fn folder(&mut self) -> std::result::Result<PathBuf, NoCopy> {
        let folder = self
            .folder
            .clone()
            .ok_or_else(|| unsupported("mapping of a routed file: no local folder for its copy"))?;
        if !self.created {
            let mut build = std::fs::DirBuilder::new();
            build.recursive(true).mode(0o700);
            made("folder", || build.create(&folder)).map_err(|e| no_entry(&folder, e))?;
            self.created = true;
        }
        Ok(folder)
    }

    /// An empty file, for the kernel's check of a call that gets no bytes.
    fn empty(&mut self) -> std::result::Result<PathBuf, NoCopy> {
        let name = self.folder()?.join("empty");
        made("file", || File::create(&name)).map_err(|e| no_entry(&name, e))?;
        Ok(name)
    }

    /// An empty folder, which the kernel answers for like any other.
    fn directory(&mut self) -> std::result::Result<PathBuf, NoCopy> {
        let name = self.folder()?.join("directory");
        let made = made("folder", || {
            std::fs::DirBuilder::new().recursive(true).create(&name)
        });
        made.map_err(|e| no_entry(&name, e))?;
        Ok(name)
    }

    fn name(&mut self) -> std::result::Result<PathBuf, NoCopy> {
        let folder = self.folder()?;
        self.next += 1;
        Ok(folder.join(format!("view-{}", self.next)))
    }

    pub(super) fn read(
        &self,
        path: &StoragePath,
        at: u64,
        out: &mut [u8],
    ) -> Option<Result<usize>> {
        let view = self.files.get(path.as_bytes())?;
        let file = File::open(&view.name);
        Some(file.and_then(|f| f.read_at(out, at)).map_err(failed))
    }

    pub(super) fn len(&self, path: &StoragePath) -> Option<Result<u64>> {
        let view = self.files.get(path.as_bytes())?;
        let found = std::fs::metadata(&view.name);
        Some(found.map(|m| m.len()).map_err(failed))
    }

    /// The view as the source of the first stored copy.
    pub(super) fn copy(&self, path: &StoragePath) -> Option<Result<Box<dyn std::io::Read>>> {
        let view = self.files.get(path.as_bytes())?;
        let file = File::open(&view.name).map_err(failed);
        Some(file.map(|f| Box::new(f) as Box<dyn std::io::Read>))
    }

    /// The store took these bytes.
    pub(super) fn wrote(&mut self, path: &StoragePath, at: u64, bytes: &[u8]) -> Result<()> {
        let Some(view) = self.files.get(path.as_bytes()) else {
            return Ok(());
        };
        view.files()
            .try_for_each(|name| open(name)?.write_all_at(bytes, at).map_err(failed))
    }

    /// The store cut or extended the file.
    pub(super) fn resized(&mut self, path: &StoragePath, len: u64) -> Result<()> {
        let Some(view) = self.files.get(path.as_bytes()) else {
            return Ok(());
        };
        view.files()
            .try_for_each(|name| open(name)?.set_len(len).map_err(failed))
    }

    /// Make the next change of this view fail.
    #[cfg(test)]
    pub(super) fn stop_writes(&mut self, path: &StoragePath) {
        let view = &self.files[path.as_bytes()];
        let read_only = std::os::unix::fs::PermissionsExt::from_mode(0o400);
        std::fs::set_permissions(&view.name, read_only).unwrap();
    }

    /// The name went. Mappings keep the file, and no name can show later stores.
    pub(super) fn forget(&mut self, path: &[u8]) {
        self.files.remove(path);
    }

    /// The run is complete, so the store has every byte.
    pub(super) fn remove(&mut self) -> Result<()> {
        self.files.clear();
        match (&self.folder, std::mem::take(&mut self.created)) {
            (Some(folder), true) => std::fs::remove_dir_all(folder).map_err(failed),
            _ => Ok(()),
        }
    }
}

impl Overlay {
    /// Name the run's local folder for views.
    pub(super) fn keep_views_in(&mut self, folder: PathBuf) {
        self.views.folder = Some(folder);
    }

    /// The size of a file with a view is the view's, whatever the host file does later.
    pub(super) fn viewed(&self, path: &StoragePath, mut stat: BlobStat) -> Result<BlobStat> {
        if let Some(len) = self.views.len(path) {
            stat.len = len?;
        }
        Ok(stat)
    }

    /// Read a file's current bytes: from its view, the store or the host.
    pub(super) fn read_file(
        &mut self,
        path: &StoragePath,
        shadow: bool,
        at: u64,
        out: &mut [u8],
    ) -> Result<usize> {
        if let Some(read) = self.views.read(path, at, out) {
            return read;
        }
        if shadow {
            let context = self.context()?;
            return self.storage.read_at(&context, path, at, out);
        }
        self.base().read_at(path, at, out)
    }

    /// Keep the view in step with a change the store took. After a failure the view could
    /// send old bytes over it, so nothing more is served or sent.
    pub(super) fn keep_step(&mut self, changed: Result<()>) -> Result<()> {
        if changed.is_err() {
            self.poisoned = true;
        }
        changed
    }

    /// More than one name in the host's folders shows this file.
    fn several_names(&mut self, path: &StoragePath, stat: &BlobStat, shadow: bool) -> Result<u64> {
        if !shadow || !self.routed_copies.contains_key(path.as_bytes()) {
            return Ok(stat.link_count);
        }
        let origin = absent(self.base().stat(path))?;
        Ok(origin.map_or(1, |s| s.link_count).max(stat.link_count))
    }

    /// Whether programs map this unchanged host file, shared, or are about to.
    pub(super) fn maps_host(&self, object: &ObjectId) -> bool {
        let lent = |l: &Loan| l.shared && l.object == *object;
        self.protected_maps.contains(object) || self.views.loans.values().any(lent)
    }

    /// Whether programs map any unchanged host file, shared, or are about to.
    pub(super) fn maps_hosts(&self) -> bool {
        !self.protected_maps.is_empty() || self.views.loans.values().any(|l| l.shared)
    }

    /// Before the first change of a file whose unchanged host bytes programs map: ask for
    /// its view. The caller moves the mappings and resolves the call again.
    pub(super) fn check_mapped(&mut self, path: &StoragePath, stat: &BlobStat) -> Result<()> {
        if !self.maps_host(&stat.object_id) {
            return Ok(());
        }
        if stat.link_count > 1 {
            return Err(unsupported(&format!(
                "first change of a mapped routed file with {} names: the run's copy would change \
                 one name only (#685)",
                stat.link_count
            )));
        }
        self.views.wanted = Some(Wanted {
            path: path.clone(),
            object: stat.object_id,
            name: self.views.name().map_err(NoCopy::reason)?,
        });
        Err(unsupported("shadow of shared mapped file"))
    }

    pub(super) fn wanted_move(&self) -> Result<Option<(MappedFile, BytePath)>> {
        let Some(wanted) = &self.views.wanted else {
            return Ok(None);
        };
        let host = MappedFile {
            path: host_name(&wanted.path)?,
            object: Some(wanted.object),
            read: true,
            write: false,
        };
        Ok(Some((host, local_name(&wanted.name)?)))
    }

    pub(super) fn moved(&mut self) -> Result<()> {
        let wanted = self.views.wanted.take();
        let wanted = wanted.ok_or_else(|| error(ErrorKind::InvalidState, "no mapping to move"))?;
        self.routed_request = self.kept_request.take();
        // A program that is mapping the file now gets the view at its report.
        self.protected_maps.remove(&wanted.object);
        let stays = |l: &Loan| !l.shared || l.object != wanted.object;
        self.views.loans.retain(|_, l| stays(l));
        let (name, due) = (wanted.name, None);
        self.views
            .files
            .insert(wanted.path.as_bytes().to_vec(), View { name, due });
        // A cached walk may hold the host's size.
        self.clear_prefixes();
        Ok(())
    }

    pub(super) fn lend(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        shared: bool,
    ) -> Result<std::result::Result<Lent, Errno>> {
        self.idle()?;
        self.views.wanted = None;
        self.views.loans.remove(&context.task);
        if !self.routed()? {
            return Err(unsupported("mapping of routed file"));
        }
        let Some(state) = context.fds.get(&fd).cloned() else {
            return Ok(Err(Errno(9)));
        };
        let found = if state.directory {
            // It has no bytes. The kernel answers for any folder alike.
            self.views.directory().and_then(|name| {
                Ok(Ok(MappedFile {
                    path: local_name(&name)?,
                    object: None,
                    read: true,
                    write: false,
                }))
            })
        } else {
            self.lend_file(context, fd, shared)
        };
        let (reason, room) = match found {
            Ok(lent) => return Ok(lent.map(Lent::File)),
            Err(NoCopy::Room(reason)) => (reason, true),
            // A limit of Umbra, or a name that went. Other failures are not the call's.
            Err(NoCopy::Failed(reason)) => match reason.kind {
                ErrorKind::UnsupportedCapability | ErrorKind::NotFound => (reason, false),
                _ => return Err(reason),
            },
        };
        // The volume without room for the copy can have none for an empty file either.
        let empty = match self.views.empty() {
            Ok(name) => Some(MappedFile {
                path: local_name(&name)?,
                object: None,
                read: state.flags.read,
                write: state.flags.write,
            }),
            Err(NoCopy::Room(_)) => None,
            Err(NoCopy::Failed(e)) => return Err(e),
        };
        Ok(Ok(Lent::Refused {
            empty,
            reason,
            room,
        }))
    }

    /// The file behind a descriptor, for its `mmap`.
    fn mapped_binding(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
    ) -> Result<std::result::Result<(FdState, StoragePath, BlobStat, bool), ResolvedAction>> {
        self.positioned_binding(context, fd).map_err(|mut e| {
            if e.context.ends_with("while open") {
                e.context = format!(
                    "mmap of a routed file: {}, and Umbra finds the file to map only by its name",
                    e.context
                );
            }
            e
        })
    }

    /// The local file for a mapping of this descriptor.
    fn lend_file(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        shared: bool,
    ) -> std::result::Result<std::result::Result<MappedFile, Errno>, NoCopy> {
        if shared {
            if let Ok((state, path)) = self.routed_binding(context, fd, true)? {
                let found = absent(self.lookup(&path))?;
                if found.is_some_and(|(s, shadow)| !shadow && s.object_id != state.object) {
                    return Err(NoCopy::Failed(unsupported(
                        "shared mmap of a routed file: its name shows another file than the one \
                         the program opened, and Umbra finds the file to map only by its name",
                    )));
                }
            }
        }
        let (state, path, stat, shadow) = match self.mapped_binding(context, fd)? {
            Ok(binding) => binding,
            Err(ResolvedAction::Deny(errno)) => return Ok(Err(errno)),
            Err(_) => return Err(error(ErrorKind::InvalidState, "descriptor of a mapping").into()),
        };
        if stat.kind != ObjectKind::File {
            return Err(error(ErrorKind::InvalidPath, "mapped object is not a file").into());
        }
        if !shadow && !state.flags.write && !self.views.files.contains_key(path.as_bytes()) {
            let object = stat.object_id;
            let loan = Loan { object, shared };
            self.views.loans.insert(context.task, loan);
            return Ok(Ok(MappedFile {
                path: host_name(&path)?,
                object: Some(object),
                read: true,
                write: false,
            }));
        }
        let writes = shared && state.flags.write;
        if writes {
            let names = self.several_names(&path, &stat, shadow)?;
            if names > 1 {
                return Err(NoCopy::Failed(unsupported(&format!(
                    "shared writable mapping of a routed file with {names} names: the run's copy \
                     would change one name only (#685)"
                ))));
            }
        }
        let name = self.view_for(&path, &stat, shadow, writes)?;
        Ok(Ok(MappedFile {
            path: local_name(&name)?,
            object: None,
            read: state.flags.read,
            write: state.flags.write,
        }))
    }

    /// The program's `mmap` of a lent file is over. `true`: it must drop that mapping and
    /// map again.
    ///
    /// A private mapping of the host file has the file's bytes of its own moment. If the
    /// run still follows the host file now, it did at that moment too. If the run changed
    /// the file meanwhile, the bytes can be from outside.
    pub(super) fn reported(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        worked: bool,
    ) -> Result<bool> {
        self.idle()?;
        let Some(loan) = self.views.loans.remove(&context.task).filter(|_| worked) else {
            return Ok(false);
        };
        if loan.shared {
            self.protected_maps.insert(loan.object);
            return Ok(false);
        }
        match self.mapped_binding(context, fd)? {
            Ok((_, path, _, shadow)) => {
                Ok(shadow || self.views.files.contains_key(path.as_bytes()))
            }
            Err(_) => Err(error(ErrorKind::InvalidState, "descriptor of a mapping")),
        }
    }

    /// The file's view, made of its current bytes if it has none. For a mapping that can
    /// write, its name is in the log before anyone can store to it.
    fn view_for(
        &mut self,
        path: &StoragePath,
        stat: &BlobStat,
        shadow: bool,
        writes: bool,
    ) -> std::result::Result<PathBuf, NoCopy> {
        let key = path.as_bytes().to_vec();
        if !self.views.files.contains_key(&key) {
            let name = self.views.name()?;
            let file = made("file", || create(&name));
            let file = file.map_err(|e| no_copy(&name, stat.len, e))?;
            self.fill(path, stat.len, shadow, &file, &name)?;
            let due = None;
            self.views.files.insert(key.clone(), View { name, due });
        }
        let view = &self.views.files[&key];
        let name = view.name.clone();
        if !writes || view.due.is_some() {
            return Ok(name);
        }
        // No mapping can write yet, so the view has exactly the stored bytes.
        let copy = name.with_extension("sent");
        if let Err(e) = std::fs::copy(&name, &copy) {
            return Err(no_copy(&copy, stat.len, e));
        }
        self.name_open(path, stat, &name)?;
        if let Some(view) = self.views.files.get_mut(&key) {
            view.due = Some(Sent {
                object: stat.object_id,
                bytes: copy,
                unflushed: BTreeSet::new(),
                lost: BTreeSet::new(),
            });
        }
        Ok(name)
    }

    fn fill(
        &mut self,
        path: &StoragePath,
        len: u64,
        shadow: bool,
        file: &File,
        name: &Path,
    ) -> std::result::Result<(), NoCopy> {
        let bound = self.transfer_bound()?;
        let mut buffer = vec![0; bound.min(len) as usize];
        let mut at = 0;
        while at < len {
            if at > 0 {
                self.renew_between_pieces()?;
            }
            let piece = &mut buffer[..bound.min(len - at) as usize];
            let read = self.read_file(path, shadow, at, piece)?;
            if read == 0 {
                let short = error(ErrorKind::ProtocolMismatch, "mapped file read is short");
                return Err(NoCopy::Failed(short));
            }
            file.write_all_at(&piece[..read], at)
                .map_err(|e| no_copy(name, len, e))?;
            at += read as u64;
        }
        Ok(())
    }

    fn name_open(&mut self, path: &StoragePath, stat: &BlobStat, view: &Path) -> Result<()> {
        let id = self.config()?.context.operation_id;
        let file = Some(MappedStores {
            object: stat.object_id,
            name: host_name(path)?,
            view: local_name(view)?,
        });
        // Set first: a failed flush may have kept the record.
        self.views.open = true;
        let record = JournalLifecycle::MappedStoresOpen { file };
        self.record(id, JournalPayload::Lifecycle(record), true)?;
        Ok(())
    }

    /// Every store of a mapping was sent and flushed.
    fn settle(&mut self) -> Result<()> {
        if self.views.open {
            let id = self.config()?.context.operation_id;
            let record = JournalLifecycle::MappedStoresOpen { file: None };
            self.record(id, JournalPayload::Lifecycle(record), true)?;
            self.views.open = false;
        }
        Ok(())
    }

    /// The views that a program can have stored to.
    pub(super) fn due_views(&self) -> Result<Vec<BytePath>> {
        let due = self.views.files.values().filter(|v| v.due.is_some());
        due.map(|v| local_name(&v.name)).collect()
    }

    /// Whether a program can have stored to this file through a mapping.
    ///
    /// `object` is the one of the open file, or the host's file that it was before its copy.
    /// A name does not decide: by now it can lead to another file, or nowhere.
    pub(super) fn due(&self, object: &ObjectId) -> Option<Vec<u8>> {
        let due = |(path, view): &(&Vec<u8>, &View)| {
            view.due.as_ref().is_some_and(|sent| {
                let copy = self.routed_copies.get(*path);
                sent.object == *object || copy == Some(&(*object, sent.object))
            })
        };
        let found = self.views.files.iter().find(due);
        found.map(|(path, _)| path.clone())
    }

    /// An `msync` that the kernel answered with 0: send what its range changed, then flush.
    pub(super) fn sync_ranges(&mut self, ranges: &[(BytePath, u64, u64)]) -> Result<Option<Errno>> {
        self.idle()?;
        let mut parts = Vec::new();
        for (name, from, until) in ranges {
            let shown = |v: &View| v.name.as_os_str().as_bytes() == name.as_bytes();
            let found = self.views.files.iter().find(|(_, v)| shown(v));
            parts.extend(found.map(|(path, _)| (path.clone(), *from, *until)));
        }
        self.sync_parts(&parts)
    }

    /// `fsync` and its variants on a file with mapped stores.
    pub(super) fn sync_file(&mut self, path: Vec<u8>) -> Result<Option<Errno>> {
        self.sync_parts(&[(path, 0, u64::MAX)])
    }

    fn sync_parts(&mut self, parts: &[(Vec<u8>, u64, u64)]) -> Result<Option<Errno>> {
        if parts.is_empty() {
            return Ok(None);
        }
        for (path, from, until) in parts {
            if !self.send(path, *from, *until)? {
                return Ok(Some(Errno(5)));
            }
        }
        let context = self.context()?;
        let scope = FlushScope::EntireRun;
        let Ok(receipt) = self.storage.flush(&FlushRequest { context, scope }) else {
            for sent in self.views.files.values_mut().filter_map(|v| v.due.as_mut()) {
                sent.lost.append(&mut sent.unflushed);
            }
            return Ok(Some(Errno(5)));
        };
        self.stable(&receipt)?;
        self.flushed();
        Ok(None)
    }

    pub(super) fn stable(&self, receipt: &DurabilityReceipt) -> Result<()> {
        let config = self.config()?;
        if receipt.run_id != config.context.run_id
            || Some(receipt.writer_epoch) != config.context.writer_epoch
            || receipt.scope != FlushScope::EntireRun
        {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid storage durability receipt",
            ));
        }
        if receipt.durability != Durability::Remote {
            return Err(unsupported(&format!(
                "fsync on a routed descriptor: the store reports {:?} and not stable storage",
                receipt.durability
            )));
        }
        Ok(())
    }

    fn flushed(&mut self) {
        for sent in self.views.files.values_mut().filter_map(|v| v.due.as_mut()) {
            sent.unflushed.clear();
        }
    }

    /// Send the pieces of one file that overlap a range and differ from the store's bytes.
    /// `false`: the store took nothing of one, and the file stays due.
    fn send(&mut self, path: &[u8], from: u64, until: u64) -> Result<bool> {
        let bound = self.transfer_bound()?.min(1 << 20);
        let target = root(path)?;
        // Taken out for the calls to the store, and put back on every way out.
        let Some(mut view) = self.views.files.remove(path) else {
            return Ok(true);
        };
        let result = self.send_view(&target, &mut view, from / bound * bound, until, bound);
        self.views.files.insert(path.to_vec(), view);
        result
    }

    fn send_view(
        &mut self,
        path: &StoragePath,
        view: &mut View,
        mut at: u64,
        until: u64,
        bound: u64,
    ) -> Result<bool> {
        let Some(sent) = view.due.as_mut() else {
            return Ok(true);
        };
        let (file, bytes) = (open(&view.name)?, open(&sent.bytes)?);
        // Read once, so that stores made meanwhile cannot extend the work.
        let end = file.metadata().map_err(failed)?.len();
        let until = until.min(end);
        let (mut now, mut before) = (vec![0; bound as usize], vec![0; bound as usize]);
        while at < until {
            let len = bound.min(end - at) as usize;
            let (now, before) = (&mut now[..len], &mut before[..len]);
            file.read_exact_at(now, at).map_err(failed)?;
            bytes.read_exact_at(before, at).map_err(failed)?;
            if now != before || sent.lost.contains(&at) {
                let mut done = 0;
                while done < len {
                    self.renew_between_pieces()?;
                    let context = self.context()?;
                    let to = at + done as u64;
                    let count = self.storage.write_at(&context, path, to, &now[done..])?;
                    if count == 0 {
                        return Ok(false);
                    }
                    sent.unflushed.insert(at);
                    bytes
                        .write_all_at(&now[done..done + count], to)
                        .map_err(failed)?;
                    done += count;
                }
            }
            sent.lost.remove(&at);
            at += len as u64;
        }
        Ok(true)
    }

    /// The end of a run, before its flush: every file a program can have stored to.
    pub(super) fn send_all(&mut self) -> Result<()> {
        let files = self.views.files.iter();
        let due: Vec<_> = files
            .filter(|(_, v)| v.due.is_some())
            .map(|(p, _)| p.clone())
            .collect();
        for path in due {
            if !self.send(&path, 0, u64::MAX)? {
                return Err(error(ErrorKind::Io, "mapped stores made no progress"));
            }
        }
        Ok(())
    }

    /// The end of a run, after its flush and before the record of its end.
    pub(super) fn sent_all(&mut self) -> Result<()> {
        self.flushed();
        self.settle()
    }
}

fn host_name(path: &StoragePath) -> Result<BytePath> {
    BytePath::new([b"/", path.as_bytes()].concat())
}

fn local_name(path: &Path) -> Result<BytePath> {
    BytePath::new(path.as_os_str().as_bytes().to_vec())
}

fn create(name: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create_new(true).mode(0o600);
    options.open(name)
}

/// The bytes left on the volume where `name` would be.
fn free(name: &Path) -> u64 {
    let mut folders = name.ancestors().skip(1);
    let found = folders.find_map(|folder| rustix::fs::statvfs(folder).ok());
    found.map_or(0, |s| s.f_bavail * s.f_frsize)
}

/// A folder or an empty file of the run's own could not be made.
fn no_entry(name: &Path, e: std::io::Error) -> NoCopy {
    if e.raw_os_error() != Some(28) {
        return NoCopy::Failed(failed(e));
    }
    NoCopy::Room(unsupported(&format!(
        "mapping of a changed routed file: no room for Umbra's local copy, not even for a new \
         entry: {} free",
        free(name)
    )))
}

/// Writing the copy `name` failed. A full volume is a limit of this machine, and is named
/// with its numbers, taken without the unfinished copy.
fn no_copy(name: &Path, need: u64, e: std::io::Error) -> NoCopy {
    if e.raw_os_error() != Some(28) {
        return NoCopy::Failed(failed(e));
    }
    // The copy is still open, so removing it alone frees nothing.
    let _ = File::options()
        .write(true)
        .open(name)
        .and_then(|copy| copy.set_len(0));
    let _ = std::fs::remove_file(name);
    let free = free(name);
    NoCopy::Room(unsupported(&format!(
        "mapping of a changed routed file: no room for Umbra's local copy: {need} bytes needed, \
         {free} free"
    )))
}
