use crate::storage::crypto::{Sha256, Sha256Hex};
use crate::storage::error::{StorageError, StorageResult};
use std::io::Read;

/// 期望的远端对象身份：长度、内容 SHA-256，以及可选的 ETag 版本约束。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedObject {
    pub length: u64,
    pub sha256: Sha256Hex,
    pub etag: Option<String>,
}

impl ExpectedObject {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len() as u64,
            sha256: Sha256Hex::from_bytes(bytes),
            etag: None,
        }
    }

    pub fn with_etag(mut self, etag: impl Into<String>) -> Self {
        self.etag = Some(etag.into());
        self
    }
}

/// 服务端响应里携带的版本线索。ETag 不是内容摘要，不能代替 SHA-256。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadbackVersion {
    pub etag: Option<String>,
    /// 可选的适配器扩展版本（例如 `X-GameHub-Version`）。
    pub version: Option<String>,
}

/// 只有完整读完并同时匹配长度和 SHA-256（以及预期提供的 ETag）才构造成功，
/// 所以成功返回的 `verified` 恒为 true。不匹配会返回 `IntegrityMismatch` 错误，
/// 不存在 `verified == false` 的成功结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedReadback {
    pub verified: bool,
    pub length: u64,
    pub sha256: Sha256Hex,
    pub etag: Option<String>,
    pub version: Option<String>,
}

/// 从 `Read` 流式读完整对象：固定 64 KiB 缓冲，不额外保存完整副本。
///
/// - 读取失败：`Retryable`（没有产生验证结论）；
/// - 长度或摘要不匹配：`IntegrityMismatch`，不可重试；
/// - 对预期 ETag 的比较同样不可重试。
pub fn verify_reader<R: Read>(
    mut reader: R,
    expected: &ExpectedObject,
    observed_version: ReadbackVersion,
) -> StorageResult<VerifiedReadback> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let read = reader.read(&mut buffer).map_err(|_| {
            StorageError::retryable(
                "READBACK_SOURCE_FAILED",
                "回读流未能完整读取，不能据此判定校验通过",
            )
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total = total.checked_add(read as u64).ok_or_else(|| {
            StorageError::integrity("READBACK_LENGTH_OVERFLOW", "回读长度超出可表示范围")
        })?;
    }

    let observed_sha256 = Sha256Hex::from_digest(&hasher.finalize());
    if total != expected.length || observed_sha256 != expected.sha256 {
        return Err(StorageError::integrity(
            "READBACK_MISMATCH",
            "完整回读的长度或 SHA-256 与预期不一致，不能视为已验证",
        ));
    }

    if let Some(expected_etag) = expected.etag.as_deref() {
        if observed_version.etag.as_deref() != Some(expected_etag) {
            return Err(StorageError::integrity(
                "READBACK_ETAG_MISMATCH",
                "完整回读的 ETag 与预期不一致，不能视为已验证",
            ));
        }
    }

    Ok(VerifiedReadback {
        verified: true,
        length: total,
        sha256: observed_sha256,
        etag: observed_version.etag,
        version: observed_version.version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn verified_readback_requires_full_length_and_digest() {
        let bytes = b"save-data-for-gamehub";
        let expected = ExpectedObject::from_bytes(bytes);
        let report = verify_reader(
            Cursor::new(bytes.to_vec()),
            &expected,
            ReadbackVersion::default(),
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(report.length, bytes.len() as u64);
        assert_eq!(report.sha256, expected.sha256);

        let mut shorter = bytes.to_vec();
        shorter.pop();
        assert_eq!(
            verify_reader(Cursor::new(shorter), &expected, ReadbackVersion::default())
                .unwrap_err()
                .kind(),
            crate::storage::StorageErrorKind::IntegrityMismatch
        );
    }

    #[test]
    fn digest_mismatch_is_non_retryable_even_when_etag_matches() {
        let original = b"original save";
        let expected = ExpectedObject::from_bytes(original).with_etag("\"etag-1\"");
        let modified = b"modified save";
        assert_eq!(modified.len(), original.len());
        let error = verify_reader(
            Cursor::new(modified.to_vec()),
            &expected,
            ReadbackVersion {
                etag: Some("\"etag-1\"".to_owned()),
                version: None,
            },
        )
        .unwrap_err();
        assert_eq!(
            error.kind(),
            crate::storage::StorageErrorKind::IntegrityMismatch
        );
        assert_eq!(error.code(), "READBACK_MISMATCH");
        assert!(!error.is_retryable());
    }

    #[test]
    fn expected_etag_must_match_when_provided() {
        let bytes = b"same bytes";
        let expected = ExpectedObject::from_bytes(bytes).with_etag("\"etag-2\"");
        let error = verify_reader(
            Cursor::new(bytes.to_vec()),
            &expected,
            ReadbackVersion {
                etag: Some("\"etag-1\"".to_owned()),
                version: None,
            },
        )
        .unwrap_err();
        assert_eq!(error.code(), "READBACK_ETAG_MISMATCH");
        assert_eq!(
            error.kind(),
            crate::storage::StorageErrorKind::IntegrityMismatch
        );

        let missing_etag = verify_reader(
            Cursor::new(bytes.to_vec()),
            &expected,
            ReadbackVersion::default(),
        )
        .unwrap_err();
        assert_eq!(missing_etag.code(), "READBACK_ETAG_MISMATCH");
    }

    #[test]
    fn readback_stream_is_fully_consumed_in_chunks() {
        struct Chunked<'a> {
            bytes: &'a [u8],
            position: usize,
            chunk: usize,
        }
        impl Read for Chunked<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let remaining = self.bytes.len() - self.position;
                let count = remaining.min(self.chunk).min(buffer.len());
                buffer[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
                self.position += count;
                Ok(count)
            }
        }

        let bytes: Vec<u8> = (0..150_000u32).map(|value| (value % 251) as u8).collect();
        let expected = ExpectedObject::from_bytes(&bytes);
        let report = verify_reader(
            Chunked {
                bytes: &bytes,
                position: 0,
                chunk: 7,
            },
            &expected,
            ReadbackVersion {
                etag: None,
                version: Some("v7".to_owned()),
            },
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(report.version.as_deref(), Some("v7"));
        assert_eq!(report.length, bytes.len() as u64);
    }

    #[test]
    fn incomplete_stream_is_not_verified() {
        struct Failing {
            once: bool,
        }
        impl Read for Failing {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if self.once {
                    return Err(std::io::Error::other("read failed"));
                }
                self.once = true;
                buffer[..4].copy_from_slice(b"half");
                Ok(4)
            }
        }
        let expected = ExpectedObject::from_bytes(b"half-and-more");
        let error = verify_reader(
            Failing { once: false },
            &expected,
            ReadbackVersion::default(),
        )
        .unwrap_err();
        assert_eq!(error.code(), "READBACK_SOURCE_FAILED");
        assert_eq!(error.kind(), crate::storage::StorageErrorKind::Retryable);
    }
}
