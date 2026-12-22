use std::fmt;
use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

const SESSION_SCHEMA: u32 = 1;
const SECRET_BYTES: usize = 32;
const SECRET_HEX_CHARS: usize = SECRET_BYTES * 2;

/// Per-launch credentials for the loopback UI service.
///
/// The bearer token authenticates management/data requests. The CSRF token is
/// additionally required for every state-changing request and is never placed
/// in a URL. Both values are redacted from `Debug` output.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SessionWire {
    schema_version: u32,
    bearer_token: String,
    csrf_token: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct UiSessionSecret {
    bearer_token: String,
    csrf_token: String,
}

impl fmt::Debug for UiSessionSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("UiSessionSecret(<redacted>)")
    }
}

impl UiSessionSecret {
    pub fn generate() -> io::Result<Self> {
        let mut bearer = [0_u8; SECRET_BYTES];
        let mut csrf = [0_u8; SECRET_BYTES];
        getrandom::getrandom(&mut bearer)
            .and_then(|()| getrandom::getrandom(&mut csrf))
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self {
            bearer_token: encode_hex(&bearer),
            csrf_token: encode_hex(&csrf),
        })
    }

    pub fn read_stdin(reader: &mut impl Read) -> io::Result<Self> {
        let mut input = String::new();
        reader.take(16 * 1024).read_to_string(&mut input)?;
        Self::from_json(&input)
    }

    pub fn from_json(input: &str) -> io::Result<Self> {
        let wire: SessionWire = serde_json::from_str(input)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        if wire.schema_version != SESSION_SCHEMA {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported UI session credential schema",
            ));
        }
        let bearer_token = normalized_secret(&wire.bearer_token)?;
        let csrf_token = normalized_secret(&wire.csrf_token)?;
        if constant_time_eq(bearer_token.as_bytes(), csrf_token.as_bytes()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "UI session credentials must be distinct",
            ));
        }
        Ok(Self {
            bearer_token,
            csrf_token,
        })
    }

    pub fn write_stdin(&self, writer: &mut impl Write) -> io::Result<()> {
        serde_json::to_writer(
            &mut *writer,
            &SessionWire {
                schema_version: SESSION_SCHEMA,
                bearer_token: self.bearer_token.clone(),
                csrf_token: self.csrf_token.clone(),
            },
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    pub(crate) fn bearer_token(&self) -> &str {
        &self.bearer_token
    }

    pub(crate) fn csrf_token(&self) -> &str {
        &self.csrf_token
    }
}

/// Data handed to the trusted UI child over stdin.
#[derive(Clone)]
pub struct UiSessionLaunch {
    endpoint: String,
    secret: UiSessionSecret,
}

impl fmt::Debug for UiSessionLaunch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UiSessionLaunch")
            .field("endpoint", &self.endpoint)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl UiSessionLaunch {
    pub fn new(endpoint: String, secret: UiSessionSecret) -> Self {
        Self { endpoint, secret }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn write_stdin(&self, writer: &mut impl Write) -> io::Result<()> {
        #[derive(Serialize)]
        struct LaunchWire<'a> {
            schema_version: u32,
            endpoint: &'a str,
            bearer_token: &'a str,
            csrf_token: &'a str,
        }
        serde_json::to_writer(
            &mut *writer,
            &LaunchWire {
                schema_version: SESSION_SCHEMA,
                endpoint: &self.endpoint,
                bearer_token: self.secret.bearer_token(),
                csrf_token: self.secret.csrf_token(),
            },
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        writer.write_all(b"\n")?;
        writer.flush()
    }
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn normalized_secret(value: &str) -> io::Result<String> {
    if value.len() != SECRET_HEX_CHARS || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "UI session credentials must contain at least 256 bits of hex-encoded entropy",
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(DIGITS[usize::from(byte >> 4)] as char);
        encoded.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_credentials_are_ephemeral_high_entropy_and_redacted() {
        let first = UiSessionSecret::generate().expect("first session");
        let second = UiSessionSecret::generate().expect("second session");
        assert_ne!(first.bearer_token(), second.bearer_token());
        assert_ne!(first.csrf_token(), second.csrf_token());
        assert_ne!(first.bearer_token(), first.csrf_token());
        assert_eq!(first.bearer_token().len(), 64);
        assert_eq!(first.csrf_token().len(), 64);
        let debug = format!("{first:?}");
        assert_eq!(debug, "UiSessionSecret(<redacted>)");
        assert!(!debug.contains(first.bearer_token()));
        assert!(!debug.contains(first.csrf_token()));
    }

    #[test]
    fn stdin_round_trip_rejects_weak_or_reused_credentials() {
        let secret = UiSessionSecret::generate().expect("session");
        let mut wire = Vec::new();
        secret.write_stdin(&mut wire).expect("serialize");
        let decoded = UiSessionSecret::read_stdin(&mut wire.as_slice()).expect("decode");
        assert_eq!(decoded, secret);

        let weak = r#"{"schema_version":1,"bearer_token":"abcd","csrf_token":"ef01"}"#;
        assert!(UiSessionSecret::from_json(weak).is_err());
        let reused = format!(
            r#"{{"schema_version":1,"bearer_token":"{}","csrf_token":"{}"}}"#,
            "0".repeat(64),
            "0".repeat(64)
        );
        assert!(UiSessionSecret::from_json(&reused).is_err());
    }
}
