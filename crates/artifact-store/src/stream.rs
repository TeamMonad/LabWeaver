
use std::{io::Write, path::Path};
use aws_sdk_s3::operation::get_object::GetObjectOutput;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use crate::{ArtifactRef, ObjectStoreError};
const COPY_BUFFER_BYTES: usize = 1024 * 1024;
pub struct VerifiedObjectFile {
    reference: ArtifactRef,
    path: tempfile::TempPath,
    sha256: String,
}
impl std::fmt::Debug for VerifiedObjectFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VerifiedObjectFile")
            .field("reference", &self.reference)
            .field("path", &self.path)
            .field("sha256", &self.sha256)
            .finish()
    }
}
impl VerifiedObjectFile {
    pub fn from_bytes(reference: ArtifactRef, bytes: &[u8]) -> Result<Self, ObjectStoreError> {
        if u64::try_from(bytes.len()).ok() != Some(reference.size_bytes) {
            return Err(ObjectStoreError::ObjectIdentityMismatch);
        }
        let temporary = NamedTempFile::new().map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        let mut output = temporary
            .reopen()
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        output
            .write_all(bytes)
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        output
            .sync_all()
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        let sha256 = format!("{:x}", Sha256::digest(bytes));
        Ok(Self {
            reference,
            path: temporary.into_temp_path(),
            sha256,
        })
    }
    #[must_use]
    pub const fn reference(&self) -> &ArtifactRef {
        &self.reference
    }
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    #[must_use]
    pub fn into_path(self) -> tempfile::TempPath {
        self.path
    }
}
pub(crate) async fn response_to_tempfile(
    response: GetObjectOutput,
    expected: ArtifactRef,
    max_object_bytes: u64,
) -> Result<VerifiedObjectFile, ObjectStoreError> {
    if expected.size_bytes == 0 || expected.size_bytes > max_object_bytes {
        return Err(ObjectStoreError::ObjectTooLarge);
    }
    if response.version_id() != Some(expected.object_version.as_str())
        || response
            .content_length()
            .and_then(|value| u64::try_from(value).ok())
            != Some(expected.size_bytes)
        || response
            .content_type()
            .is_none_or(|value| value != expected.media_type)
    {
        return Err(ObjectStoreError::ObjectIdentityMismatch);
    }
    let temporary = NamedTempFile::new().map_err(|_| ObjectStoreError::ObjectUnavailable)?;
    let path = temporary.into_temp_path();
    let mut output = tokio::fs::File::create(&path)
        .await
        .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
    let mut input = response.body.into_async_read();
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    let mut hasher = Sha256::new();
    let mut copied = 0_u64;
    loop {
        let read = input
            .read(&mut buffer)
            .await
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        if read == 0 {
            break;
        }
        copied = copied
            .checked_add(u64::try_from(read).map_err(|_| ObjectStoreError::ObjectTooLarge)?)
            .ok_or(ObjectStoreError::ObjectTooLarge)?;
        if copied > expected.size_bytes {
            return Err(ObjectStoreError::ObjectIdentityMismatch);
        }
        output
            .write_all(&buffer[..read])
            .await
            .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
        hasher.update(&buffer[..read]);
    }
    output
        .flush()
        .await
        .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
    output
        .sync_all()
        .await
        .map_err(|_| ObjectStoreError::ObjectUnavailable)?;
    drop(output);
    if copied != expected.size_bytes {
        return Err(ObjectStoreError::ObjectIdentityMismatch);
    }
    let sha256 = format!("{:x}", hasher.finalize());
    Ok(VerifiedObjectFile {
        reference: expected,
        path,
        sha256,
    })
}
