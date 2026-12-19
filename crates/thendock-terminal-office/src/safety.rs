use thendock_core::{CoreError, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteTargetState {
    None,
    Safe(String),
    Withheld,
    Invalid,
}

pub(crate) fn classify_remote_target(raw: &str) -> RemoteTargetState {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return RemoteTargetState::None;
    }
    if contains_control(trimmed) || looks_credential_bearing(trimmed) {
        RemoteTargetState::Withheld
    } else {
        RemoteTargetState::Safe(trimmed.to_owned())
    }
}

pub(crate) fn validate_path_text(value: &str, label: &str) -> CoreResult<()> {
    if value.trim().is_empty() {
        return Err(CoreError::InvalidInput(format!("{label} cannot be empty")));
    }
    if contains_control(value) {
        return Err(CoreError::InvalidInput(format!(
            "{label} cannot contain control characters"
        )));
    }
    Ok(())
}

pub(crate) fn validate_shell_identifier(value: &str) -> CoreResult<()> {
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(CoreError::InvalidInput(
            "shell must be a short executable identifier without command text".to_owned(),
        ))
    }
}

pub(crate) fn sanitize_error_detail(detail: &str) -> String {
    let cleaned: String = detail
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let mut result = cleaned.trim().chars().take(240).collect::<String>();
    if cleaned.trim().chars().count() > 240 {
        result.push_str("...");
    }
    result
}

fn contains_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn looks_credential_bearing(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    if lowered.contains("bearer ")
        || lowered.contains("private key")
        || has_credential_assignment(&lowered)
    {
        return true;
    }
    let after_scheme = value
        .find("://")
        .map(|index| &value[index + 3..])
        .unwrap_or(value);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if let Some((userinfo, _)) = authority.rsplit_once('@') {
        if userinfo.contains(':') {
            return true;
        }
    }
    if let Some(index) = value.find(|ch| matches!(ch, '?' | '#')) {
        for pair in value[index + 1..].split(['&', ';', '#']) {
            let key = pair
                .split_once('=')
                .map(|(key, _)| key)
                .unwrap_or(pair)
                .to_ascii_lowercase();
            if is_credential_key(&key) {
                return true;
            }
        }
    }
    false
}

fn has_credential_assignment(lowered: &str) -> bool {
    const KEYS: [&str; 11] = [
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "credential",
        "access_key",
    ];
    KEYS.iter().any(|key| {
        lowered.match_indices(key).any(|(index, _)| {
            let rest = lowered[index + key.len()..].trim_start();
            rest.starts_with('=') || rest.starts_with(':')
        })
    })
}

fn is_credential_key(key: &str) -> bool {
    [
        "pass",
        "pwd",
        "token",
        "secret",
        "key",
        "auth",
        "credential",
    ]
    .iter()
    .any(|fragment| key.contains(fragment))
}
