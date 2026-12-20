//! Construct a pending RJ2 image independently of the provider.
use umbra_core::{StorageOperation, StorageRequest};
pub fn intent(mut request: StorageRequest) -> Vec<u8> {
    let raw = match &mut request.operation {
        StorageOperation::WriteAt { bytes, .. } => std::mem::take(bytes),
        _ => vec![],
    };
    let metadata = serde_json::to_vec(&request).unwrap();
    let mut result = b"RJ2".to_vec();
    result.extend((metadata.len() as u32).to_le_bytes());
    result.extend((raw.len() as u32).to_le_bytes());
    result.extend(metadata);
    result.extend(raw);
    result.extend(b"null");
    result
}
