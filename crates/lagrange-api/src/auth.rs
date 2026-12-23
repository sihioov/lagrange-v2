//! Single-Owner local authentication primitives: Argon2id password hashes,
//! RFC 6238 TOTP (SHA-1, 30-second step, 6 digits), session/CSRF tokens, and
//! the `__Host-lagrange_sid` session cookie.
//!
//! Raw secrets are always wrapped in `lagrange_core::domain::Secret` and never
//! appear in `Debug`, `Display`, errors, or logs.

use std::fmt;
use std::path::Path;

use argon2::password_hash::rand_core::{CryptoRng, RngCore as LegacyRngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use lagrange_core::domain::Secret;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

pub const DEFAULT_ISSUER: &str = "Lagrange v2";
pub const SESSION_COOKIE_NAME: &str = "__Host-lagrange_sid";
pub const SESSION_MAX_AGE_SECS: i64 = 43_200;
pub const SESSION_IDLE_TIMEOUT_SECS: i64 = 14_400;
pub const TOTP_PERIOD_SECS: i64 = 30;
pub const TOTP_DIGITS: u32 = 6;
pub const MAX_LOGIN_FAILURES: i32 = 5;
pub const LOCKOUT_DURATION_SECS: i64 = 900;

type HmacSha1 = Hmac<Sha1>;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("failed to read or write owner auth file")]
    Io(#[from] std::io::Error),
    #[error("invalid owner auth JSON")]
    Json(#[from] serde_json::Error),
    #[error("invalid base32 TOTP secret")]
    InvalidBase32,
    #[error("owner password hashing failed")]
    PasswordHash,
    #[error("owner auth configuration is invalid")]
    InvalidAuthFile,
}

/// On-disk owner enrollment file. `Debug` is redacted because the struct
/// carries raw secrets before they are wrapped in `OwnerAuthConfig`.
#[derive(Clone, Serialize, Deserialize)]
pub struct OwnerAuthFile {
    pub password_phc: String,
    pub totp_secret_base32: String,
    pub issuer: String,
}

impl fmt::Debug for OwnerAuthFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerAuthFile")
            .field("password_phc", &"<redacted>")
            .field("totp_secret_base32", &"<redacted>")
            .field("issuer", &self.issuer)
            .finish()
    }
}

/// In-memory owner auth config. Secrets are wrapped in `Secret<T>`.
#[derive(Clone)]
pub struct OwnerAuthConfig {
    pub password_phc: Secret<String>,
    pub totp_secret: Secret<Vec<u8>>,
    pub issuer: String,
}

impl fmt::Debug for OwnerAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerAuthConfig")
            .field("password_phc", &"<redacted>")
            .field("totp_secret", &"<redacted>")
            .field("issuer", &self.issuer)
            .finish()
    }
}

pub struct InitOwnerAuth {
    pub totp_secret_base32: String,
    pub otpauth_uri: String,
}

/// Reads `OWNER_AUTH_FILE` and immediately wraps the raw values in `Secret`.
pub fn load_owner_auth_config(path: &Path) -> Result<OwnerAuthConfig, AuthError> {
    let bytes = std::fs::read(path)?;
    let file: OwnerAuthFile = serde_json::from_slice(&bytes)?;
    let secret = decode_totp_secret_base32(&file.totp_secret_base32)?;
    if file.password_phc.trim().is_empty() || secret.is_empty() {
        return Err(AuthError::InvalidAuthFile);
    }
    let issuer = if file.issuer.trim().is_empty() {
        DEFAULT_ISSUER.to_owned()
    } else {
        file.issuer
    };
    Ok(OwnerAuthConfig {
        password_phc: Secret::new(file.password_phc),
        totp_secret: Secret::new(secret),
        issuer,
    })
}

pub fn encode_totp_secret_base32(secret: &[u8]) -> String {
    BASE32_NOPAD.encode(secret)
}

pub fn decode_totp_secret_base32(encoded: &str) -> Result<Vec<u8>, AuthError> {
    let normalized: String = encoded
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '=')
        .collect::<String>()
        .to_ascii_uppercase();
    if normalized.is_empty() {
        return Err(AuthError::InvalidBase32);
    }
    BASE32_NOPAD
        .decode(normalized.as_bytes())
        .map_err(|_| AuthError::InvalidBase32)
}

/// OS-backed RNG adapter implementing the `rand_core 0.6` traits expected by
/// `argon2::password_hash::SaltString::generate`.
struct OwnerOsRng;

impl LegacyRngCore for OwnerOsRng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0u8; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0u8; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        rand::rng().fill_bytes(dest);
    }

    fn try_fill_bytes(
        &mut self,
        dest: &mut [u8],
    ) -> Result<(), argon2::password_hash::rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

impl CryptoRng for OwnerOsRng {}

/// Hashes an owner password with Argon2id (`m=65536, t=3, p=1`) into PHC text.
pub fn hash_owner_password(password: &str) -> Result<String, AuthError> {
    let params = Params::new(65_536, 3, 1, None).map_err(|_| AuthError::PasswordHash)?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OwnerOsRng);
    let phc = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| AuthError::PasswordHash)?;
    Ok(phc.to_string())
}

/// Verifies an owner password against a stored Argon2id PHC string.
pub fn verify_owner_password(password: &str, phc: &Secret<String>) -> bool {
    let Ok(parsed) = PasswordHash::new(phc.expose()) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Generates the RFC 6238 TOTP code for an explicit 30-second time step.
pub fn generate_totp_code(secret: &[u8], step: u64) -> String {
    let mut mac = HmacSha1::new_from_slice(secret).expect("HMAC-SHA1 accepts keys of any length");
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[19] & 0x0f);
    let binary = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let modulo = 10u32.pow(TOTP_DIGITS);
    format!("{:0width$}", binary % modulo, width = TOTP_DIGITS as usize)
}

/// Verifies a 6-digit TOTP code with `-1/0/+1` step drift using constant-time
/// comparison and returns the matched step for monotonic replay protection.
pub fn verify_totp_code(secret: &Secret<Vec<u8>>, code: &str, unix_secs: i64) -> Option<i64> {
    if code.len() != TOTP_DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if unix_secs < 0 {
        return None;
    }
    let current_step = unix_secs / TOTP_PERIOD_SECS;
    for candidate in [current_step - 1, current_step, current_step + 1] {
        if candidate < 0 {
            continue;
        }
        let expected = generate_totp_code(secret.expose(), candidate as u64);
        let matches: bool = expected.as_bytes().ct_eq(code.as_bytes()).into();
        if matches {
            return Some(candidate);
        }
    }
    None
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Generates 32 random bytes rendered as 64 lowercase hex characters.
pub fn generate_random_hex_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

pub fn sha256_bytes(token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Derives the per-session CSRF token from the random session token so only
/// SHA-256 hashes need to be persisted while `/auth/session` can still return
/// the same CSRF token the login response issued.
pub fn derive_csrf_token(session_token: &str) -> String {
    hex_encode(&sha256_bytes(&format!("{session_token}:lagrange-csrf-v1")))
}

pub fn verify_csrf_header(provided: &str, expected_hash: &[u8]) -> bool {
    if expected_hash.len() != 32 {
        return false;
    }
    let actual = sha256_bytes(provided);
    bool::from(actual.as_slice().ct_eq(expected_hash))
}

pub fn build_session_cookie(token: &str, cookie_secure: bool) -> String {
    if cookie_secure {
        format!(
            "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={SESSION_MAX_AGE_SECS}"
        )
    } else {
        format!(
            "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_MAX_AGE_SECS}"
        )
    }
}

pub fn clear_session_cookie(cookie_secure: bool) -> String {
    if cookie_secure {
        format!(
            "{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
        )
    } else {
        format!(
            "{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
        )
    }
}

pub fn parse_session_cookie(cookie_header: &str) -> Option<String> {
    for part in cookie_header.split(';') {
        let part = part.trim();
        if let Some((name, value)) = part.split_once('=')
            && name.trim() == SESSION_COOKIE_NAME
        {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), AuthError> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

/// Writes a new `0600` owner auth file and returns the one-time enrollment
/// Base32 secret and `otpauth://` URI.
pub fn init_owner_auth_file(path: &Path, password: &str) -> Result<InitOwnerAuth, AuthError> {
    if password.is_empty() {
        return Err(AuthError::InvalidAuthFile);
    }
    let mut secret = [0u8; 20];
    rand::rng().fill_bytes(&mut secret);
    let totp_secret_base32 = encode_totp_secret_base32(&secret);
    let password_phc = hash_owner_password(password)?;
    let issuer = DEFAULT_ISSUER.to_owned();
    let file = OwnerAuthFile {
        password_phc,
        totp_secret_base32: totp_secret_base32.clone(),
        issuer: issuer.clone(),
    };
    let json = serde_json::to_vec_pretty(&file)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    write_private_file(path, &json)?;

    let issuer_enc = issuer.replace(' ', "%20");
    let otpauth_uri = format!(
        "otpauth://totp/{issuer_enc}:Owner?secret={totp_secret_base32}&issuer={issuer_enc}&algorithm=SHA1&digits=6&period=30"
    );
    Ok(InitOwnerAuth {
        totp_secret_base32,
        otpauth_uri,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn argon2id_hash_and_verify_roundtrip() {
        let phc = hash_owner_password("s3cret-passw0rd").expect("hash");
        assert!(phc.starts_with("$argon2id$"));
        let wrapped = Secret::new(phc);
        assert!(verify_owner_password("s3cret-passw0rd", &wrapped));
        assert!(!verify_owner_password("wrong-password", &wrapped));
    }

    #[test]
    fn totp_matches_rfc6238_sha1_reference_vectors() {
        let secret = b"12345678901234567890";
        let cases = [
            (1u64, "287082"),          // T=59 -> 94287082
            (37_037_036u64, "081804"), // T=1111111109 -> 07081804
            (37_037_037u64, "050471"), // T=1111111111 -> 14050471
            (41_152_263u64, "005924"), // T=1234567890 -> 89005924
            (66_666_666u64, "279037"), // T=2000000000 -> 69279037
        ];
        for (step, expected) in cases {
            assert_eq!(generate_totp_code(secret, step), expected);
        }
    }

    #[test]
    fn totp_verify_accepts_one_step_drift_and_returns_matched_step() {
        let secret = Secret::new(b"12345678901234567890".to_vec());
        let unix_secs = 1_700_000_000i64;
        let current = unix_secs / TOTP_PERIOD_SECS;
        for offset in [-1i64, 0, 1] {
            let code = generate_totp_code(secret.expose(), (current + offset) as u64);
            assert_eq!(
                verify_totp_code(&secret, &code, unix_secs),
                Some(current + offset)
            );
        }
        let outside = generate_totp_code(secret.expose(), (current + 2) as u64);
        assert_eq!(verify_totp_code(&secret, &outside, unix_secs), None);
        assert_eq!(verify_totp_code(&secret, "000000x", unix_secs), None);
        assert_eq!(verify_totp_code(&secret, "abcdef", unix_secs), None);
    }

    #[test]
    fn random_tokens_are_64_hex_chars_and_csrf_check_is_constant_time() {
        let a = generate_random_hex_token();
        let b = generate_random_hex_token();
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b);

        let hash = sha256_bytes(&a);
        assert!(verify_csrf_header(&a, &hash));
        assert!(!verify_csrf_header(&b, &hash));
        assert!(!verify_csrf_header(&a, &hash[..31]));
    }

    #[test]
    fn session_cookie_builder_and_parser_honor_secure_flag() {
        let secure = build_session_cookie("deadbeef", true);
        assert!(secure.starts_with(
            "__Host-lagrange_sid=deadbeef; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=43200"
        ));
        let local = build_session_cookie("deadbeef", false);
        assert!(!local.contains("; Secure"));
        assert_eq!(
            parse_session_cookie(&format!("other=1; {local}; trailing=2")),
            Some("deadbeef".to_owned())
        );
        assert!(clear_session_cookie(true).contains("Max-Age=0"));
    }

    #[test]
    fn init_owner_auth_file_writes_private_json_and_returns_uri() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("owner_auth.json");
        let init = init_owner_auth_file(&path, "owner-password").expect("init");
        assert!(
            init.otpauth_uri
                .starts_with("otpauth://totp/Lagrange%20v2:Owner?")
        );
        assert!(init.otpauth_uri.contains(&init.totp_secret_base32));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let config = load_owner_auth_config(&path).expect("load");
        assert!(verify_owner_password(
            "owner-password",
            &config.password_phc
        ));
        assert!(!verify_owner_password("other", &config.password_phc));
        assert!(!config.totp_secret.expose().is_empty());
        let debug = format!("{config:?}");
        assert!(!debug.contains("$argon2"));
        assert!(!debug.contains(&init.totp_secret_base32));
    }
}
