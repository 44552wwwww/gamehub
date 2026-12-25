//! Windows 当前用户 DPAPI 凭证。
//!
//! 只处理 `ConvertFrom-SecureString` 的无 `-Key` 形式：文件内容是单行十六进制
//! DPAPI blob（以 `01000000d08c9ddf...` 开头），解密后是 UTF-16LE 密码。
//! 密码/密文只在内存和密文文件中出现；本模块的所有错误都是静态代码，Debug
//! 永远只显示脱敏占位，不会包含明文、密文、用户名或文件内容。
//!
//! DPAPI 以当前 Windows 用户为保护范围（不设置 `CRYPTPROTECT_LOCAL_MACHINE`）。
//! 用户目录下的密文文件权限依赖用户配置目录的默认 ACL；即使文件被复制走，
//! 其他 Windows 用户也无法用其 DPAPI 密钥解开。

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use crate::storage::transport::{CredentialError, CredentialSource, SecretHeader};

/// 凭据密文文件大小上限。DPAPI blob 远小于此值；这里只防止误读超大文件。
pub const MAX_DPAPI_FILE_BYTES: u64 = 256 * 1024;
/// 密码字符数上限（与 Basic 授权头长度限制相容）。
pub const MAX_PASSWORD_CHARS: usize = 1024;
/// 用户名长度上限。
pub const MAX_USERNAME_CHARS: usize = 128;

/// 内存中的密码原文。`Debug` 永远只显示 `<redacted>`；Drop 时尽力清零。
pub struct SecretString {
    value: String,
}

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
        }
    }

    pub(crate) fn expose(&self) -> &str {
        &self.value
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString(<redacted>)")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: 全部替换为 0 字节后仍是合法 UTF-8；仅用于减少明文在内存中的驻留。
        unsafe {
            self.value.as_bytes_mut().fill(0);
        }
    }
}

fn invalid_password() -> CredentialError {
    CredentialError::new("INVALID_PASSWORD")
}

fn credential_too_large() -> CredentialError {
    CredentialError::new("CREDENTIAL_FILE_TOO_LARGE")
}

fn invalid_hex() -> CredentialError {
    CredentialError::new("CREDENTIAL_FILE_INVALID_HEX")
}

fn file_read_failed() -> CredentialError {
    CredentialError::new("CREDENTIAL_FILE_READ_FAILED")
}

fn file_write_failed() -> CredentialError {
    CredentialError::new("CREDENTIAL_FILE_WRITE_FAILED")
}

/// 把密码编码为 UTF-16LE 字节（`ConvertFrom-SecureString` 的明文形式）。
fn password_utf16le(password: &str) -> Vec<u8> {
    password
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<u8>>()
}

fn decode_password_utf16le(mut bytes: Vec<u8>) -> Result<SecretString, CredentialError> {
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        bytes.fill(0);
        return Err(CredentialError::new("CREDENTIAL_PAYLOAD_INVALID"));
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    bytes.fill(0);
    let mut text = String::from_utf16(&units)
        .map_err(|_| CredentialError::new("CREDENTIAL_PAYLOAD_INVALID"))?;
    while text.ends_with('\0') {
        text.pop();
    }
    if text.is_empty() || text.chars().count() > MAX_PASSWORD_CHARS {
        return Err(invalid_password());
    }
    Ok(SecretString::new(text))
}

#[cfg(windows)]
fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, CredentialError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    if plain.is_empty() || plain.len() > u32::MAX as usize {
        return Err(CredentialError::new("DPAPI_INPUT_INVALID"));
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: 输入/输出 blob 指向本栈帧内有效内存；不使用可选熵、描述、提示或
    // LOCAL_MACHINE 标志，因此保护范围是当前登录 Windows 用户。
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(CredentialError::new("DPAPI_PROTECT_FAILED"));
    }
    let result = if output.pbData.is_null() || output.cbData == 0 {
        Err(CredentialError::new("DPAPI_PROTECT_FAILED"))
    } else {
        // SAFETY: CryptProtectData 成功时返回 cbData 个有效字节。
        Ok(unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec())
    };
    if !output.pbData.is_null() {
        // SAFETY: pbData 由 CryptProtectData 通过 LocalAlloc 分配，必须用 LocalFree 释放。
        unsafe {
            LocalFree(output.pbData as *mut core::ffi::c_void);
        }
    }
    result
}

#[cfg(not(windows))]
fn dpapi_protect(_plain: &[u8]) -> Result<Vec<u8>, CredentialError> {
    Err(CredentialError::new("DPAPI_UNAVAILABLE"))
}

#[cfg(windows)]
fn dpapi_unprotect(blob: &[u8]) -> Result<Vec<u8>, CredentialError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    if blob.is_empty() || blob.len() > u32::MAX as usize {
        return Err(CredentialError::new("DPAPI_INPUT_INVALID"));
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: 同 protect；描述指针传 null 表示不需要输出描述。
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(CredentialError::new("DPAPI_UNPROTECT_FAILED"));
    }
    let mut result = if output.pbData.is_null() || output.cbData == 0 {
        Err(CredentialError::new("DPAPI_UNPROTECT_FAILED"))
    } else {
        // SAFETY: CryptUnprotectData 成功时返回 cbData 个有效字节。
        Ok(unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec())
    };
    if !output.pbData.is_null() {
        // SAFETY: pbData 由 DPAPI 通过 LocalAlloc 分配。
        unsafe {
            LocalFree(output.pbData as *mut core::ffi::c_void);
        }
    }
    if result.is_err() {
        result = Err(CredentialError::new("DPAPI_UNPROTECT_FAILED"));
    }
    result
}

#[cfg(not(windows))]
fn dpapi_unprotect(_blob: &[u8]) -> Result<Vec<u8>, CredentialError> {
    Err(CredentialError::new("DPAPI_UNAVAILABLE"))
}

/// 校验密码入参（不打印）。密码不能为空，字符数不超过 [`MAX_PASSWORD_CHARS`]。
pub fn validate_password(password: &str) -> Result<(), CredentialError> {
    if password.is_empty() || password.chars().count() > MAX_PASSWORD_CHARS {
        return Err(invalid_password());
    }
    Ok(())
}

/// 用当前用户 DPAPI 加密密码，返回 PowerShell `ConvertFrom-SecureString` 兼容的
/// 小写十六进制字符串（不含换行）。失败只返回静态错误码。
pub fn protect_password(password: &str) -> Result<String, CredentialError> {
    validate_password(password)?;
    let mut plain = password_utf16le(password);
    let blob = dpapi_protect(&plain);
    plain.fill(0);
    Ok(hex::encode(blob?))
}

/// 解密十六进制 DPAPI blob，返回 UTF-16LE 密码。不保留任何中间明文缓冲。
pub fn unprotect_password_hex(hex_text: &str) -> Result<SecretString, CredentialError> {
    let trimmed = hex_text.trim();
    if trimmed.is_empty() || trimmed.len() % 2 != 0 {
        return Err(invalid_hex());
    }
    let blob = hex::decode(trimmed).map_err(|_| invalid_hex())?;
    let plain = dpapi_unprotect(&blob)?;
    decode_password_utf16le(plain)
}

fn read_hex_file(path: &Path) -> Result<String, CredentialError> {
    let metadata = fs::metadata(path).map_err(|_| file_read_failed())?;
    if !metadata.is_file() {
        return Err(file_read_failed());
    }
    if metadata.len() > MAX_DPAPI_FILE_BYTES {
        return Err(credential_too_large());
    }
    let bytes = fs::read(path).map_err(|_| file_read_failed())?;
    if bytes.len() as u64 > MAX_DPAPI_FILE_BYTES {
        return Err(credential_too_large());
    }
    let text = String::from_utf8(bytes).map_err(|_| invalid_hex())?;
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() % 2 != 0 || hex::decode(trimmed).is_err() {
        return Err(invalid_hex());
    }
    Ok(trimmed.to_owned())
}

/// 读取 `ConvertFrom-SecureString` 十六进制密文文件，返回已校验的十六进制文本
/// （用于复制/seed，不解密也不暴露密码）。
pub fn read_protected_password_hex_file(path: &Path) -> Result<String, CredentialError> {
    read_hex_file(path)
}

/// 从十六进制 DPAPI 密文文件解出密码。错误不包含路径、密文或明文。
pub fn read_protected_password_file(path: &Path) -> Result<SecretString, CredentialError> {
    let hex_text = read_hex_file(path)?;
    unprotect_password_hex(&hex_text)
}

/// 原子写入 `ConvertFrom-SecureString` 十六进制密文。`hex_text` 必须是 DPAPI blob
/// 的十六进制文本；写入前会校验格式。文件仅在当前用户目录内使用。
pub fn write_protected_password_hex_file(
    path: &Path,
    hex_text: &str,
) -> Result<(), CredentialError> {
    let trimmed = hex_text.trim();
    if trimmed.is_empty() || trimmed.len() % 2 != 0 || hex::decode(trimmed).is_err() {
        return Err(invalid_hex());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| file_write_failed())?;
    }
    let parent = path.parent().ok_or_else(file_write_failed)?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(file_write_failed)?;
    let temp = parent.join(format!(".{name}.tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut content = trimmed.as_bytes().to_vec();
    content.push(b'\n');
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&content)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    content.fill(0);
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(file_write_failed());
    }
    if fs::rename(&temp, path).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(file_write_failed());
    }
    Ok(())
}

/// DPAPI 加密密码并写成 `ConvertFrom-SecureString` 兼容的十六进制密文文件。
pub fn write_protected_password_file(path: &Path, password: &str) -> Result<(), CredentialError> {
    let hex_text = protect_password(password)?;
    write_protected_password_hex_file(path, &hex_text)
}

fn basic_authorization(
    username: &str,
    secret: &SecretString,
) -> Result<SecretHeader, CredentialError> {
    let mut raw = Vec::with_capacity(username.len() + 1 + secret.expose().len());
    raw.extend_from_slice(username.as_bytes());
    raw.push(b':');
    raw.extend_from_slice(secret.expose().as_bytes());
    let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);
    raw.fill(0);
    SecretHeader::new(format!("Basic {encoded}"))
        .map_err(|_| CredentialError::new("INVALID_AUTHORIZATION_HEADER"))
}

/// 从当前用户 DPAPI 密文文件按需解密的 `CredentialSource`。
///
/// - `authorization()` 只在真正发送请求时调用；成功解密后缓存在内存中；
/// - 不实现 `Debug` 明文输出（手写实现仅显示占位）；
/// - `invalidate()` 后下一次发送会重新读取并解密密文文件。
pub struct DpapiCredentialSource {
    username: String,
    credential_path: Option<PathBuf>,
    cached: Option<SecretString>,
}

impl DpapiCredentialSource {
    pub fn new(username: impl Into<String>, credential_path: impl Into<PathBuf>) -> Self {
        Self {
            username: username.into(),
            credential_path: Some(credential_path.into()),
            cached: None,
        }
    }

    /// 仅内存的短生命周期凭据（不写盘、不序列化），用于刚输入密码时的只读探针。
    pub fn from_password(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            credential_path: None,
            cached: Some(SecretString::new(password)),
        }
    }

    fn load(&mut self) -> Result<(), CredentialError> {
        if self.cached.is_some() {
            return Ok(());
        }
        let path = self
            .credential_path
            .as_deref()
            .ok_or_else(|| CredentialError::new("CREDENTIALS_UNAVAILABLE"))?;
        let secret = read_protected_password_file(path)?;
        self.cached = Some(secret);
        Ok(())
    }
}

impl fmt::Debug for DpapiCredentialSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DpapiCredentialSource")
            .field("username", &"<redacted>")
            .field("credential_path", &"<redacted>")
            .field("cached", &self.cached.is_some())
            .finish()
    }
}

impl CredentialSource for DpapiCredentialSource {
    fn authorization(&mut self) -> Option<SecretHeader> {
        if self.load().is_err() {
            return None;
        }
        basic_authorization(&self.username, self.cached.as_ref()?).ok()
    }

    fn reauthorize(&mut self) -> Result<(), CredentialError> {
        self.invalidate();
        self.load()
    }

    fn invalidate(&mut self) {
        self.cached = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_password() -> String {
        // 仅测试用随机合成密码；不读取任何真实文件，也不打印。
        format!("gh-synthetic-{}", uuid::Uuid::new_v4().simple())
    }

    #[test]
    fn hex_file_validation_rejects_missing_invalid_and_oversize() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_protected_password_hex_file(&dir.path().join("missing.dpapi")).is_err());
        let invalid = dir.path().join("invalid.dpapi");
        fs::write(&invalid, b"zz").unwrap();
        assert_eq!(
            read_protected_password_hex_file(&invalid)
                .unwrap_err()
                .code(),
            "CREDENTIAL_FILE_INVALID_HEX"
        );
        let huge = dir.path().join("huge.dpapi");
        fs::write(&huge, vec![b'0'; (MAX_DPAPI_FILE_BYTES + 2) as usize]).unwrap();
        assert_eq!(
            read_protected_password_hex_file(&huge).unwrap_err().code(),
            "CREDENTIAL_FILE_TOO_LARGE"
        );
    }

    #[test]
    fn debug_never_contains_the_secret_or_ciphertext() {
        let secret = SecretString::new("synthetic-secret-value-not-real");
        let debug = format!("{secret:?}");
        assert!(!debug.contains("synthetic-secret-value-not-real"));
        assert!(debug.contains("redacted"));
        let source = DpapiCredentialSource::from_password("u", "synthetic-secret-value-not-real");
        let debug = format!("{source:?}");
        assert!(!debug.contains("synthetic-secret-value-not-real"));
        assert!(!debug.contains("u\""));
        let _ = source;
    }

    #[test]
    fn in_memory_source_builds_basic_header_only_when_asked() {
        let mut source = DpapiCredentialSource::from_password("alice", "synthetic-password");
        let header = source.authorization().expect("header");
        let expected = base64::engine::general_purpose::STANDARD.encode("alice:synthetic-password");
        assert_eq!(header.expose(), format!("Basic {expected}"));
        assert!(!format!("{header:?}").contains(&expected));
    }

    #[test]
    #[cfg(windows)]
    fn dpapi_roundtrip_with_synthetic_password_never_leaks_plaintext() {
        let password = synthetic_password();
        let hex_text = protect_password(&password).expect("protect synthetic password");
        // ConvertFrom-SecureString 的无 Key 形式以 DPAPI provider GUID 开始。
        assert!(hex_text.starts_with("01000000d08c9ddf"));
        assert!(!hex_text.contains(&password));
        assert!(!hex_text.to_lowercase().contains(&password.to_lowercase()));
        let decoded = unprotect_password_hex(&hex_text).expect("unprotect synthetic password");
        assert_eq!(decoded.expose(), password);
        assert!(!format!("{decoded:?}").contains(&password));

        // 篡改密文必须失败且错误中无任何密码/密文。
        let mut tampered = hex_text.clone();
        tampered.replace_range(
            40..42,
            if &tampered[40..42] == "00" {
                "01"
            } else {
                "00"
            },
        );
        let error = unprotect_password_hex(&tampered).unwrap_err();
        let error_text = format!("{error:?} {error}");
        assert!(!error_text.contains(&password));
        assert!(!error_text.contains(&hex_text));
    }

    #[test]
    #[cfg(windows)]
    fn dpapi_file_roundtrip_matches_convert_from_secure_string_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic.dpapi");
        let password = synthetic_password();
        write_protected_password_file(&path, &password).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.trim().starts_with("01000000d08c9ddf"));
        assert_eq!(text.lines().count(), 1);
        assert!(!text.contains(&password));
        let hex_text = read_protected_password_hex_file(&path).unwrap();
        assert_eq!(hex_text, text.trim());
        assert_eq!(
            read_protected_password_file(&path).unwrap().expose(),
            password
        );

        let mut source = DpapiCredentialSource::new("alice", &path);
        assert!(source.authorization().is_some());
        source.invalidate();
        assert!(source.authorization().is_some());

        let mut wrong = fs::read_to_string(&path).unwrap();
        wrong.replace_range(40..42, if &wrong[40..42] == "00" { "01" } else { "00" });
        fs::write(&path, wrong).unwrap();
        let mut source = DpapiCredentialSource::new("alice", &path);
        assert!(source.authorization().is_none());
        assert!(source.reauthorize().is_err());
    }

    #[test]
    #[cfg(windows)]
    fn empty_and_overlong_passwords_are_rejected_without_writing() {
        assert_eq!(protect_password("").unwrap_err().code(), "INVALID_PASSWORD");
        let too_long = "x".repeat(MAX_PASSWORD_CHARS + 1);
        assert_eq!(
            protect_password(&too_long).unwrap_err().code(),
            "INVALID_PASSWORD"
        );
    }
}
