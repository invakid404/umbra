//! Construct a pending RJ3 image independently of the provider.
use umbra_core::{StorageOperation, StorageRequest};
pub fn intent(mut request: StorageRequest) -> Vec<u8> {
    let raw = match &mut request.operation {
        StorageOperation::WriteAt { bytes, .. } => {
            use sha2::{Digest, Sha256};
            let mut identity = (bytes.len() as u32).to_le_bytes().to_vec();
            identity.extend(Sha256::digest(&*bytes));
            bytes.clear();
            identity
        }
        _ => vec![],
    };
    let metadata = serde_json::to_vec(&request).unwrap();
    let mut result = b"RJ3".to_vec();
    result.extend((metadata.len() as u32).to_le_bytes());
    result.extend((raw.len() as u32).to_le_bytes());
    result.extend(metadata);
    result.extend(raw);
    result.extend(b"null");
    result
}
