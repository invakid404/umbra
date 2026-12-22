//! Provider executable; constructs only this package's backend after the handshake.
#![forbid(unsafe_code)]
#[cfg(unix)]
fn run() -> umbra_core::Result<()> {
    umbra_storage::provider::serve_provider(umbra_storage_nfs_userspace::PROVIDER_ID, |options| {
        umbra_storage_nfs_userspace::NfsUserspaceStorage::connect(
            umbra_storage_nfs_userspace::NfsUserspaceConfig::from_options(options)?,
        )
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
    #[cfg(feature = "test-provider-exit-order")]
    umbra_core::provider::exit_order::started("storage");
    let result = run();
    #[cfg(feature = "test-provider-exit-order")]
    umbra_core::provider::exit_order::ended("storage", result.is_err());
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
