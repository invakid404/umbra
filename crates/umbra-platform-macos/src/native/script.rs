//! Darwin descendant script dispatch. The caller stays stopped across the run lookup.
use super::*;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use umbra_platform::SyscallAbi;

pub(super) enum Ask {
    /// The kernel has answered with the twin. This is the place to write the name.
    Own {
        pid: i32,
        buffer: OwnBuffer,
        launch: cache::Launch,
    },
    /// The loader is about to look at this file, or to `open` it. It also opens the folders
    /// on the way to a library, to follow links.
    Library { open: bool },
}
pub(super) struct Lookup {
    thread: ThreadId,
    regs: RegisterSet,
    path: BytePath,
    deadline: Instant,
    file: File,
    interpreter: Option<BytePath>,
    /// Not a launch: a running program's file, or a library.
    own: Option<Ask>,
}

#[cfg(all(test, feature = "test-park-order"))]
impl Lookup {
    /// The time for the answer is over.
    pub(super) fn expire(&mut self) {
        self.deadline = Instant::now();
    }
}

enum File {
    Image,
    Missing,
    Denied,
    Unsupported,
    Text(Vec<u8>),
}

// A single bounded read; never launch another helper or reserve another ledger
// slot for ordinary binaries. Reject devices before opening and check the fd too.
fn probe(path: &Path, deadline: Instant) -> Result<File> {
    check_time(deadline)?;
    let meta = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(File::Missing),
        _ => return Ok(File::Unsupported),
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| error("script open", e))?;
    let opened = file.metadata().map_err(|e| error("script metadata", e))?;
    if !opened.is_file() || (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
        return Ok(File::Unsupported);
    }
    let mut data = [0; 512];
    let len = file.read(&mut data).map_err(|e| error("script read", e))?;
    check_time(deadline)?;
    if matches!(
        data[..len],
        [0xcf | 0xce, 0xfa, 0xed, 0xfe, ..]
            | [0xfe, 0xed, 0xfa, 0xce | 0xcf, ..]
            | [0xca, 0xfe, 0xba, 0xbe | 0xbf, ..]
            | [0xbe | 0xbf, 0xba, 0xfe, 0xca, ..]
    ) {
        return Ok(File::Image);
    }
    let name = cstr(path.as_os_str().as_bytes())?;
    // SAFETY: name is a live NUL-terminated path. Check owner/ACL access, not
    // whether some other user has an execute bit.
    if unsafe { libc::access(name.as_ptr(), libc::X_OK) } != 0 {
        return Ok(File::Denied);
    }
    if opened.mode() & 0o6000 != 0 {
        return Ok(File::Unsupported);
    }
    Ok(File::Text(data[..len].to_vec()))
}

#[derive(Clone, Copy)]
pub(super) struct Vectors {
    args: u64,
    env: Option<u64>,
}
impl Vectors {
    #[cfg(test)]
    pub(super) fn test(args: u64, env: Option<u64>) -> Self {
        Self { args, env }
    }
    pub(super) fn save(regs: &RegisterSet) -> Result<[u64; 4]> {
        Ok([get(regs, 1)?, get(regs, 2)?, get(regs, 3)?, get(regs, 4)?])
    }
    pub(super) fn restore(regs: &mut RegisterSet, saved: [u64; 4]) -> Result<()> {
        for (i, value) in saved.into_iter().enumerate() {
            set(regs, i + 1, value)?;
        }
        Ok(())
    }
    pub(super) fn apply(self, regs: &mut RegisterSet, slot: usize) -> Result<()> {
        set(regs, slot, self.args)?;
        if let Some(env) = self.env {
            set(regs, slot + 1, env)?;
        }
        Ok(())
    }
}
struct Expansion {
    args: Vec<u8>,
    env: Option<Vec<u8>>,
}
pub(super) fn install(s: &mut Session, data: &[u8]) -> Result<u64> {
    let address = s.allocate(data)?;
    let mut pointers = Vec::new();
    let mut offset = 0;
    for arg in data.split_inclusive(|b| *b == 0) {
        pointers.extend_from_slice(
            &address
                .checked_add(offset)
                .ok_or_else(|| unsupported("vector address overflow"))?
                .to_le_bytes(),
        );
        offset += arg.len() as u64;
    }
    pointers.extend_from_slice(&[0; 8]);
    s.allocate(&pointers)
}

pub(super) fn check_time(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(error("watchdog", "script preparation timed out"));
    }
    Ok(())
}

fn words(header: &[u8]) -> Option<Vec<&[u8]>> {
    let line = header.get(..header.len().min(512))?.strip_prefix(b"#!")?;
    let end = line.iter().position(|b| matches!(b, b'\n' | b'#'))?;
    let parts: Vec<_> = line[..end]
        .split(|b| matches!(b, b' ' | b'\t'))
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty() && !line[..end].contains(&0)).then_some(parts)
}

// Snapshot the caller's strings, not just its pointer table. Charge both argv
// and envp, including NULs, pointers and the interpreter expansion.
fn vector(
    memory: &mut dyn TraceMemory,
    address: u64,
    budget: &mut usize,
    deadline: Instant,
) -> Result<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    let mut slot = address;
    let invalid = || unsupported("malformed launch vector");
    let large = || unsupported("launch exceeds ARG_MAX");
    if slot == 0 {
        return Err(invalid());
    }
    loop {
        check_time(deadline)?;
        *budget = budget.checked_sub(8).ok_or_else(large)?;
        let next = slot.checked_add(8).ok_or_else(invalid)?;
        let mut bytes = [0; 8];
        memory.read(slot, &mut bytes)?;
        slot = next;
        let mut addr = u64::from_le_bytes(bytes);
        if addr == 0 {
            return Ok(args);
        }
        let mut value = Vec::new();
        loop {
            check_time(deadline)?;
            let mut chunk = [0; 256];
            let size = chunk.len().min(4096 - (addr as usize & 4095)).min(*budget);
            if size == 0 {
                return Err(large());
            }
            let next = addr.checked_add(size as u64).ok_or_else(invalid)?;
            memory.read(addr, &mut chunk[..size])?;
            if let Some(len) = chunk[..size].iter().position(|b| *b == 0) {
                *budget -= len + 1;
                value.extend_from_slice(&chunk[..len]);
                args.push(value);
                break;
            }
            *budget -= size;
            value.extend_from_slice(&chunk[..size]);
            addr = next;
        }
    }
}

fn ensure_insert(
    mut vars: Vec<Vec<u8>>,
    insert: Option<&Path>,
    budget: usize,
    ordinary: bool,
) -> Result<Option<Vec<u8>>> {
    let mut env_data = None;
    if let Some(lib) = insert {
        let prefix = format!("{}=", interpose::INSERT_VARIABLE);
        let mut entry = prefix.as_bytes().to_vec();
        entry.extend_from_slice(lib.as_os_str().as_bytes());
        let mut found = false;
        for var in &vars {
            if var.starts_with(prefix.as_bytes()) {
                if found || *var != entry {
                    return Err(unsupported(if ordinary {
                        "conflicting exec interposer"
                    } else {
                        "conflicting interpreter interposer"
                    }));
                }
                found = true;
            }
        }
        if !found {
            // Ordinary exec still has to read argv. If the original vectors
            // already exceed ARG_MAX, the caller must get the kernel's E2BIG.
            if !ordinary && budget < entry.len() + 9 {
                return Err(unsupported("interpreter environment exceeds ARG_MAX"));
            }
            vars.push(entry);
            let mut bytes = Vec::new();
            for var in vars {
                bytes.extend(var);
                bytes.push(0);
            }
            env_data = Some(bytes);
        }
    }
    Ok(env_data)
}

/// A spawned child's environment: the caller's entries, then the interposer
/// setting. `None` leaves the call as it is, and the kernel answers it. That
/// covers an entry of the setting's name, whatever its value; a list that is
/// null, unreadable or larger than `room`; an argument list that is null, empty
/// or unreadable at its start; and lists not read before the deadline. Entries
/// that are not `name=value` are passed on as they are, because the kernel takes
/// them. The arguments take no part of `room`.
pub(super) fn spawn_environment(
    memory: &mut dyn TraceMemory,
    (args, env): (u64, u64),
    lib: &Path,
    mut room: usize,
    deadline: Instant,
) -> Option<Vec<Vec<u8>>> {
    check_time(deadline).ok()?;
    let mut first = [0; 8];
    if args == 0 || memory.read(args, &mut first).is_err() || first == [0; 8] {
        return None;
    }
    let vars = vector(memory, env, &mut room, deadline).ok()?;
    // The last read can end after the deadline.
    add_setting(vars, check_time(deadline), lib)
}

/// The list with the setting added, if it was read in time and has no entry of
/// that name.
fn add_setting(mut vars: Vec<Vec<u8>>, in_time: Result<()>, lib: &Path) -> Option<Vec<Vec<u8>>> {
    in_time.ok()?;
    let mut entry = format!("{}=", interpose::INSERT_VARIABLE).into_bytes();
    if vars.iter().any(|var| var.starts_with(&entry)) {
        return None;
    }
    entry.extend_from_slice(lib.as_os_str().as_bytes());
    vars.push(entry);
    Some(vars)
}

// Only ordinary routed exec reaches here. Leave unreadable vectors to the
// kernel; a spent lookup budget, however, must still stop the run.
pub(super) fn ordinary(
    memory: &mut dyn TraceMemory,
    regs: &RegisterSet,
    lib: &Path,
    deadline: Instant,
) -> Result<Option<Vec<u8>>> {
    check_time(deadline)?;
    // SAFETY: sysconf reads a scalar system limit without pointer arguments.
    let mut budget = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) })
        .map_err(|_| unsupported("ARG_MAX unavailable"))?;
    let env = get(regs, 2)?;
    let vars = if env == 0 {
        budget = budget
            .checked_sub(8)
            .ok_or_else(|| unsupported("environment exceeds ARG_MAX"))?;
        vec![]
    } else if let Ok(vars) = vector(memory, env, &mut budget, deadline) {
        vars
    } else {
        check_time(deadline)?;
        return Ok(None);
    };
    // An exact entry needs no argv read or scratch space.
    let Some(data) = ensure_insert(vars, Some(lib), budget, true)? else {
        return Ok(None);
    };
    if vector(memory, get(regs, 1)?, &mut budget, deadline).is_err() {
        check_time(deadline)?;
        return Ok(None);
    }
    if budget < lib.as_os_str().as_bytes().len() + interpose::INSERT_VARIABLE.len() + 10 {
        return Err(unsupported("exec interposer exceeds ARG_MAX"));
    }
    check_time(deadline)?;
    Ok(Some(data))
}

fn expand(
    memory: &mut dyn TraceMemory,
    argv: u64,
    env: u64,
    line: &[&[u8]],
    path: &[u8],
    insert: Option<&Path>,
    deadline: Instant,
) -> Result<Expansion> {
    // SAFETY: sysconf reads a scalar system limit without pointer arguments.
    let mut budget = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) })
        .map_err(|_| unsupported("ARG_MAX unavailable"))?;
    let args = vector(memory, argv, &mut budget, deadline)?;
    let first = args.first().ok_or_else(|| unsupported("empty argv"))?;
    let vars = if env != 0 {
        vector(memory, env, &mut budget, deadline)?
    } else {
        budget = budget
            .checked_sub(8)
            .ok_or_else(|| unsupported("environment exceeds ARG_MAX"))?;
        Vec::new()
    };
    budget += first.len() + 9;
    let mut data = Vec::new();
    for arg in line.iter().copied().chain([path]) {
        budget = budget
            .checked_sub(arg.len() + 9)
            .ok_or_else(|| unsupported("expanded argv exceeds ARG_MAX"))?;
        data.extend_from_slice(arg);
        data.push(0);
    }
    for arg in &args[1..] {
        data.extend_from_slice(arg);
        data.push(0);
    }
    // A caller can supply a fresh environment. Only the run's published
    // interposer may be inserted into a routed interpreter.
    let env_data = ensure_insert(vars, insert, budget, false)?;
    Ok(Expansion {
        args: data,
        env: env_data,
    })
}

const MODIFIED: &str =
    "modified in run, and Umbra can start only the program file that the host has";

fn refuse(path: &BytePath, kind: &str, reason: &str) -> UmbraError {
    unsupported(format!(
        "cannot supervise {kind} {}: {reason}",
        path.as_bytes().escape_ascii()
    ))
}

impl MacosTraceBackend {
    pub(super) fn lookup_script(
        &mut self,
        index: usize,
        thread: ThreadId,
        regs: &RegisterSet,
        path: &BytePath,
        deadline: Instant,
    ) -> Result<bool> {
        let name = Path::new(OsStr::from_bytes(path.as_bytes()));
        let file = probe(name, deadline).map_err(|e| refuse(path, "program", &e.to_string()))?;
        if !self.launch_view && matches!(file, File::Image) {
            return Ok(false);
        }
        let s = &mut self.sessions[index];
        if s.script.is_some() {
            return Err(refuse(path, "program", "lookup already pending"));
        }
        s.script = Some(Lookup {
            thread,
            regs: regs.clone(),
            path: path.clone(),
            deadline,
            file,
            interpreter: None,
            own: None,
        });
        self.events.push_back(TraceEvent::ScriptLookup {
            task: s.id,
            thread,
            path: path.clone(),
        });
        Ok(true)
    }

    /// The time for an answer about a file. It is checked when the supervisor calls again:
    /// a late reply is refused, and so is a wait for the next event without a reply. While
    /// the supervisor looks the file up it makes no such call, so this alone does not end
    /// a lookup that never returns.
    pub(super) fn answer_in_time(lookup: &Lookup) -> Result<()> {
        if lookup.own.is_some() && Instant::now() >= lookup.deadline {
            return Err(refuse(
                &lookup.path,
                "a program that uses",
                "the run did not say within 10 seconds whether it still has this file",
            ));
        }
        Ok(())
    }

    /// Ask whether the run still sees a running program's file as the host has it.
    pub(super) fn ask_own(
        &mut self,
        index: usize,
        thread: ThreadId,
        regs: &RegisterSet,
        path: BytePath,
        own: Ask,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        #[cfg(feature = "read-path-witness")]
        let deadline = if matches!(own, Ask::Own { .. }) && cache::order::take("late-answer") {
            Instant::now()
        } else {
            deadline
        };
        let s = &mut self.sessions[index];
        if s.script.is_some() {
            return Err(refuse(&path, "program", "lookup already pending"));
        }
        s.script = Some(Lookup {
            thread,
            regs: regs.clone(),
            path: path.clone(),
            deadline,
            file: File::Image,
            interpreter: None,
            own: Some(own),
        });
        self.events.push_back(TraceEvent::ScriptLookup {
            task: s.id,
            thread,
            path,
        });
        Ok(())
    }

    pub(super) fn script_reply(
        &mut self,
        index: usize,
        thread: ThreadId,
        view: ScriptView,
    ) -> Result<()> {
        let lookup = self.sessions[index]
            .script
            .take()
            .ok_or_else(|| unsupported("unsolicited script reply"))?;
        Self::answer_in_time(&lookup)?;
        let Lookup {
            thread: owner,
            regs,
            path,
            deadline,
            file,
            interpreter: pending,
            own,
        } = lookup;
        if let Some(own) = own {
            if thread != owner {
                return Err(refuse(&path, "program", "wrong lookup thread"));
            }
            let name = path.as_bytes().escape_ascii();
            let s = &mut self.sessions[index];
            return match (own, view) {
                // A folder of the run. No library is read from it, and the files in it are
                // asked about by their own names.
                (Ask::Library { open: true }, ScriptView::Unverified)
                    if !Path::new(OsStr::from_bytes(path.as_bytes())).is_file()
                        && !special_file(path.as_bytes()) =>
                {
                    s.return_stop(thread, ReturnKind::Plain)
                }
                (Ask::Library { .. }, ScriptView::Unverified) => Err(unsupported(format!("cannot load library {name}: Umbra cannot tell whether the run still has the host's file, so it does not use that one"))),
                (Ask::Own { .. }, ScriptView::Unverified) => Err(unsupported(format!("cannot tell a program its own path {name}: Umbra cannot tell whether the run still has this file"))),
                // The file is gone for the run. That was true of the process only if it
                // still runs the program.
                (Ask::Own { pid, buffer, launch }, ScriptView::Removed) => {
                    self.own_gone(index, thread, regs, pid, buffer, &launch)
                }
                // Another file under the name does not change a running program's name.
                (Ask::Own { buffer, .. }, _) => s.own_answer(thread, regs, buffer, None, Ok(path.as_bytes())),
                // The loader says itself that a folder or a device is no library, and goes on.
                (Ask::Library { .. }, ScriptView::Base | ScriptView::NotAFile) => s.return_stop(thread, ReturnKind::Plain),
                (Ask::Library { .. }, ScriptView::Removed) => {
                    let mut regs = regs;
                    abi::DarwinArm64Abi.emulate_result(&mut regs, &EmulatedResult { outcome: OperationOutcome::Failure(Errno(libc::ENOENT)), memory_writes: vec![] })?;
                    s.set_regs(thread, &regs)?;
                    s.continue_absorbed()
                }
                (Ask::Library { .. }, _) => Err(unsupported(format!("cannot load library {name}: the run changed it, and Umbra cannot yet give the loader the run's copy"))),
            };
        }
        let kind = if matches!(&file, File::Text(bytes) if bytes.starts_with(b"#!")) {
            "script"
        } else {
            "program"
        };
        let refusal = |reason: &str| refuse(&path, kind, reason);
        // A mounted run keeps its earlier words.
        let modified = if self.tells_own_path() {
            MODIFIED
        } else {
            "modified in run"
        };
        if thread != owner {
            return Err(refusal("wrong lookup thread"));
        }
        if let Some(name) = &pending {
            let reason = match view {
                ScriptView::Base => None,
                ScriptView::Unverified | ScriptView::NotAFile => Some("cannot verify launch path"),
                ScriptView::Modified | ScriptView::Removed | ScriptView::ShadowNonScript => {
                    Some(modified)
                }
            };
            if let Some(reason) = reason {
                return Err(refusal(&format!(
                    "interpreter {}: {reason}",
                    name.as_bytes().escape_ascii()
                )));
            }
        } else {
            match view {
                ScriptView::Base => (),
                // Without an answer of its own, a mounted run goes on to the preparation,
                // which does not find the file.
                ScriptView::ShadowNonScript
                    if matches!(file, File::Missing) && !self.tells_own_path() => {}
                ScriptView::ShadowNonScript if matches!(file, File::Missing) => {
                    return Err(refusal("only the run has this path, and Umbra can start only a program the host has"));
                }
                ScriptView::Unverified | ScriptView::NotAFile => {
                    return Err(refusal("cannot verify launch path"))
                }
                ScriptView::Modified | ScriptView::Removed | ScriptView::ShadowNonScript => {
                    return Err(refusal(modified))
                }
            }
        }
        let answer = |s: &mut Session, mut regs: RegisterSet, code| {
            abi::DarwinArm64Abi.emulate_result(
                &mut regs,
                &EmulatedResult {
                    outcome: OperationOutcome::Failure(Errno(code)),
                    memory_writes: vec![],
                },
            )?;
            s.set_regs(thread, &regs)?;
            s.continue_run()
        };
        let source = Path::new(OsStr::from_bytes(path.as_bytes()));
        if self.routed_group && view == ScriptView::Base && matches!(file, File::Missing) {
            return answer(&mut self.sessions[index], regs, libc::ENOENT);
        }
        if matches!(file, File::Missing | File::Image) {
            let twin = self.prepare_twin(source, deadline, self.local_development)?;
            // Proof 1 can spend the remaining lookup budget without a sleep.
            #[cfg(feature = "shutdown-witness")]
            let deadline = if self.routed_group
                && std::env::var_os("UMBRA_TEST_EXEC_LOOKUP_EXPIRED").is_some()
            {
                Instant::now()
            } else {
                deadline
            };
            return self.start_twin(index, thread, regs, twin, None, deadline);
        }
        let line = match &file {
            File::Denied => return answer(&mut self.sessions[index], regs, libc::EACCES),
            File::Text(bytes) => words(bytes),
            _ => return Err(refusal("cannot verify executable file")),
        };
        let Some(line) = line else {
            return answer(&mut self.sessions[index], regs, libc::ENOEXEC);
        };
        let interpreter = Path::new(OsStr::from_bytes(line[0]));
        if pending.is_none() && interpreter.is_absolute() {
            // Keep the same stopped call, header and deadline for both lookups.
            let name = BytePath::new(line[0])?;
            let s = &mut self.sessions[index];
            s.script = Some(Lookup {
                thread,
                regs,
                path,
                deadline,
                file,
                interpreter: Some(name.clone()),
                own: None,
            });
            self.events.push_back(TraceEvent::ScriptLookup {
                task: s.id,
                thread,
                path: name,
            });
            return Ok(());
        }
        // A verified cache hit can come from an executable copy with the
        // same basename and digest. Its mode says nothing about this path.
        if interpreter.is_absolute() {
            let name = cstr(line[0])?;
            // SAFETY: name is a live NUL-terminated interpreter path.
            if unsafe { libc::access(name.as_ptr(), libc::X_OK) } != 0 {
                let cause = std::io::Error::last_os_error();
                if cause.raw_os_error() == Some(libc::EACCES) {
                    return answer(&mut self.sessions[index], regs, libc::EACCES);
                }
                return Err(refusal(&format!(
                    "interpreter {}: {cause}",
                    line[0].escape_ascii()
                )));
            }
        }
        let prepare = || -> Result<Option<(cache::Launch, Expansion)>> {
            if !interpreter.is_absolute() {
                return Err(unsupported("relative interpreter"));
            }
            match probe(interpreter, deadline)? {
                File::Text(_) => return Ok(None),
                File::Image => (),
                _ => return Err(unsupported("interpreter unavailable")),
            }
            let slot = if get(&regs, 16)? == 244 { 3 } else { 1 };
            let data = expand(
                &mut &*self.sessions[index].task,
                get(&regs, slot)?,
                get(&regs, slot + 1)?,
                &line,
                path.as_bytes(),
                self.interposer.as_ref().map(|(lib, _, _)| lib.as_path()),
                deadline,
            )?;
            let twin = self.prepare_twin(interpreter, deadline, false)?;
            check_time(deadline)?;
            Ok(Some((twin, data)))
        };
        let context = |mut e: UmbraError| {
            e.context = format!(
                "script {} via {}: {}",
                path.as_bytes().escape_ascii(),
                line[0].escape_ascii(),
                e.context
            );
            e
        };
        let Some((twin, data)) = prepare().map_err(context)? else {
            return answer(&mut self.sessions[index], regs, libc::ENOEXEC);
        };
        let s = &mut self.sessions[index];
        let argv = Vectors {
            args: install(s, &data.args).map_err(context)?,
            env: data
                .env
                .as_deref()
                .map(|e| install(s, e))
                .transpose()
                .map_err(context)?,
        };
        self.start_twin(index, thread, regs, twin, Some(argv), deadline)
            .map_err(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twinsign_plan() {
        let mut line = b"#!  /usr/bin/printf\t <%s> a b  \t".to_vec();
        line.resize(511, b' ');
        line.push(b'\n');
        println!("twinsign: LF at byte 512, separate arguments, comment and CR");
        assert_eq!(
            words(&line).unwrap(),
            [b"/usr/bin/printf".as_slice(), b"<%s>", b"a", b"b"]
        );
        line.insert(511, b' ');
        assert!(words(&line).is_none());
        assert_eq!(
            words(b"#!/bin/echo x\r#tail\n").unwrap(),
            [b"/bin/echo".as_slice(), b"x\r"]
        );
        for bad in [
            b"text\n".as_slice(),
            b"#!\n",
            b"#!/bin/sh",
            b"#! /bin/\0sh\n",
        ] {
            assert!(words(bad).is_none());
        }
    }

    struct Memory(Vec<u8>);
    impl TraceMemory for Memory {
        fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
            let start = address as usize;
            let slice = self
                .0
                .get(start..start + out.len())
                .ok_or_else(|| unsupported("invalid address"))?;
            out.copy_from_slice(slice);
            Ok(())
        }
    }

    #[test]
    fn twinsign_registers() {
        println!("twinsign: exec and spawn pointer restoration preserves result and carry");
        for slot in [1, 3] {
            for (result, flags) in [(0, 0), (13, 1 << 29)] {
                let mut regs = RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap();
                for i in 1..=4 {
                    set(&mut regs, i, 100 + i as u64).unwrap();
                }
                let saved = Vectors::save(&regs).unwrap();
                let mut expected = regs.clone();
                Vectors {
                    args: 999,
                    env: Some(1000),
                }
                .apply(&mut regs, slot)
                .unwrap();
                assert_eq!(get(&regs, slot).unwrap(), 999);
                assert_eq!(get(&regs, slot + 1).unwrap(), 1000);
                for r in [&mut regs, &mut expected] {
                    set(r, 0, result).unwrap();
                    set(r, CPSR, flags).unwrap();
                }
                Vectors::restore(&mut regs, saved).unwrap();
                assert_eq!(regs, expected);
            }
        }
    }

    #[test]
    fn twinsign_vectors() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut mem = Memory(vec![0; 8192]);
        let line = [b"/bin/bash".as_slice(), b"-pu"];
        let expand_at =
            |m: &mut Memory, argv, env| expand(m, argv, env, &line, b"/my link", None, deadline);
        println!("twinsign: invalid, empty, >256 and oversized vectors");
        for argv in [0, 8, 8192, u64::MAX] {
            assert!(expand_at(&mut mem, argv, 0).is_err());
        }
        for slot in 1..=300 {
            mem.0[slot * 8..slot * 8 + 8].copy_from_slice(&4096u64.to_le_bytes());
        }
        mem.0[4096] = b'x';
        let saved = mem.0.clone();
        let data = expand_at(&mut mem, 8, 0).unwrap().args;
        assert_eq!(
            data,
            [
                b"/bin/bash\0-pu\0/my link\0".as_slice(),
                &b"x\0".repeat(299)
            ]
            .concat()
        );
        assert_eq!(mem.0, saved);
        assert!(expand_at(&mut mem, 8, u64::MAX).is_err());
        mem.0[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(expand_at(&mut mem, 8, 0).is_err());
        mem.0[8..16].copy_from_slice(&4096u64.to_le_bytes());
        mem.0[4096..].fill(1);
        assert!(expand_at(&mut mem, 8, 0).is_err());
        mem.0[8191] = 0;
        assert!(expand_at(&mut mem, 8, 0).is_err());
    }

    #[test]
    fn routed_spawn_env_lists() {
        const ARGS: u64 = 8;
        const LIST: u64 = 64;
        const TEXT: u64 = 512;
        let lib = Path::new("/lib");
        let setting = format!("{}=/lib", interpose::INSERT_VARIABLE).into_bytes();
        // One argument at ARGS, then `entries` at LIST with their text.
        let build = |entries: &[&[u8]]| {
            let mut bytes = vec![0; 4096];
            let mut put = |at: u64, value: &[u8]| {
                bytes[at as usize..at as usize + value.len()].copy_from_slice(value)
            };
            put(ARGS, &TEXT.to_le_bytes());
            let mut text = TEXT;
            for (i, entry) in entries.iter().enumerate() {
                put(LIST + 8 * i as u64, &text.to_le_bytes());
                put(text, entry);
                text += entry.len() as u64 + 1;
            }
            Memory(bytes)
        };
        // Over a century away: these cases do not depend on time.
        let never = Instant::now() + Duration::from_secs(u32::MAX.into());
        let read = |entries: &[&[u8]], args| {
            spawn_environment(&mut build(entries), (args, LIST), lib, 1024, never)
        };
        for entries in [
            &[][..],
            &[b"SAME=1".as_slice(), b"SAME=2"],
            &[b"EMPTY="],
            &[b"PAIR=a=b="],
            &[b"A=1".as_slice(), b"BROKEN", b"=value", b"", b"B=2"],
        ] {
            let mut expected: Vec<Vec<u8>> = entries.iter().map(|e| e.to_vec()).collect();
            expected.push(setting.clone());
            println!("routed: list of {} gets the setting", entries.len());
            assert_eq!(read(entries, ARGS), Some(expected));
        }
        println!("routed: list with the setting is left alone");
        assert_eq!(read(&[b"A=1".as_slice(), &setting, b"B=2"], ARGS), None);
        // Null, empty and unreadable arguments.
        for args in [0, LIST + 8, 1 << 20] {
            println!("routed: arguments at {args} leave the list alone");
            assert_eq!(read(&[b"A=1"], args), None);
        }
        // Arguments longer than the room do not count against it.
        println!("routed: long arguments take no room");
        let mut memory = build(&[b"A=1"]);
        memory.0.resize(8192, 1);
        memory.0[ARGS as usize..ARGS as usize + 8].copy_from_slice(&4096u64.to_le_bytes());
        assert!(spawn_environment(&mut memory, (ARGS, LIST), lib, 64, never).is_some());
        // The time check after the last read decides whether the list is used.
        let vars = vec![b"A=1".to_vec()];
        println!("routed: list read in time gets the setting");
        let expected = vec![b"A=1".to_vec(), setting];
        assert_eq!(add_setting(vars.clone(), Ok(()), lib), Some(expected));
        println!("routed: list read too late is dropped");
        let spent = check_time(Instant::now());
        assert!(spent.is_err());
        assert_eq!(add_setting(vars, spent, lib), None);
        println!("routed: spawn-env-lists checked=1");
    }
}
