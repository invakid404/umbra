//! Provider executable; constructs only this package's backend after the handshake.
#![forbid(unsafe_code)]
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn run() -> umbra_core::Result<()> {
    use umbra_platform::TraceControl;
    let mut managed = umbra_isolation::managed::executable::entry()
        .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))?;
    if managed.as_ref().is_some_and(|entry| {
        entry.role != umbra_core::managed::Role::Provider
            || entry.parent.role != umbra_core::managed::Role::CleanupOwner
    }) {
        return Err(umbra_core::provider::protocol_error(
            "invalid managed provider role",
        ));
    }
    // #205: end with the owner, not with the terminal's signals.
    umbra_platform_macos::keep_lifetime_with_owner()?;
    let owner = umbra_platform_macos::OwnerIdentity::parent()?;
    umbra_isolation::managed::executable::startup_observation(
        "provider-accept-begin",
        Some(umbra_core::managed::Role::Provider),
    );
    let (mut connection, mut backend) =
        umbra_core::provider::accept("macos", "platform", |options| {
            let options = if options.is_empty() {
                umbra_platform_macos::Options::default()
            } else {
                serde_json::from_slice(options)
                    .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))?
            };
            let backend = umbra_platform_macos::MacosTraceBackend::new(options);
            let caps = backend.capabilities().capabilities;
            Ok((backend, caps))
        })?;
    umbra_isolation::managed::executable::startup_observation(
        "provider-accept-end",
        Some(umbra_core::managed::Role::Provider),
    );
    backend.observe_owner(owner, connection.observation_stream()?)?;
    if let Some(entry) = managed.as_mut() {
        entry
            .publish_provider_readiness()
            .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))?;
        umbra_platform::provider::serve_preparation_mount_table(&mut connection, &mut backend)?;
        entry
            .await_provider_go()
            .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))?;
        backend.install_managed_admission(
            entry,
            Box::new(|| {
                umbra_isolation::managed::boot_nanos()
                    .map(|now| now.saturating_add(5_000_000_000))
                    .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))
            }),
        )?;
    }
    umbra_platform::provider::serve_session(
        connection,
        umbra_platform::PlatformSession {
            control: Box::new(backend),
            abi: Box::new(umbra_platform_macos::DarwinArm64Abi),
        },
    )
}
#[cfg(all(unix, not(all(target_os = "macos", target_arch = "aarch64"))))]
fn run() -> umbra_core::Result<()> {
    umbra_platform::provider::serve_provider("macos", |options| {
        let options = if options.is_empty() {
            umbra_platform_macos::Options::default()
        } else {
            serde_json::from_slice(options)
                .map_err(|e| umbra_core::provider::protocol_error(e.to_string()))?
        };
        Ok(umbra_platform::PlatformSession {
            control: Box::new(umbra_platform_macos::MacosTraceBackend::new(options)),
            abi: Box::new(umbra_platform_macos::DarwinArm64Abi),
        })
    })
}
#[cfg(not(unix))]
fn run() -> umbra_core::Result<()> {
    Err(umbra_core::UmbraError::new(
        umbra_core::ErrorKind::UnsupportedCapability,
        "provider",
        "local IPC requires Unix",
    ))
}
fn main() {
    // A SID 1 run has two groups. Start the inside observer here so its
    // parent is already in the group and contributes no job-control edge.
    #[cfg(feature = "shutdown-witness")]
    let observer = std::env::var_os("UMBRA_SESSION_OBSERVER").map(|program| {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let mut child = Command::new(program)
            .arg(std::env::var_os("UMBRA_SESSION_GROUP_LOG").unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        child
    });
    let result = run();
    #[cfg(feature = "shutdown-witness")]
    if let Some(mut child) = observer {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
