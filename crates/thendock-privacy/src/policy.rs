use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thendock_core::{
    CoreError, CoreResult, ExclusionKind, ExclusionRule, GapReason, PrivacyDecision,
};

use crate::fsutil::atomic_write;
use crate::rules::{
    default_rules, rule_matches, PrivacyWindow, ScreenPrivacyDecision, WindowContext,
    WindowVisibility, REASON_ACTIVE_WINDOW_EXCLUDED, REASON_LOCATION_UNCERTAIN,
    REASON_PROCESS_EXCLUDED, REASON_TITLE_EXCLUDED, REASON_VISIBILITY_UNCERTAIN,
    REASON_WEBSITE_EXCLUDED,
};

const SCHEMA_VERSION: u32 = 1;
const MAX_RULES: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PolicyFile {
    schema_version: u32,
    rules: Vec<ExclusionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusionPolicy {
    pub rules: Vec<ExclusionRule>,
}

impl Default for ExclusionPolicy {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl ExclusionPolicy {
    pub fn with_defaults() -> Self {
        Self {
            rules: default_rules(),
        }
    }

    pub fn empty() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.rules.len() > MAX_RULES {
            return Err(CoreError::InvalidInput("too_many_exclusion_rules".into()));
        }
        let mut ids = HashSet::new();
        let mut patterns = HashSet::new();
        for rule in &self.rules {
            validate_rule(rule)?;
            if !ids.insert(rule.id.as_str()) {
                return Err(CoreError::InvalidInput("duplicate_rule_id".into()));
            }
            let key = format!("{:?}:{}", rule.kind, rule.pattern.trim().to_lowercase());
            if !patterns.insert(key) {
                return Err(CoreError::InvalidInput("duplicate_rule_pattern".into()));
            }
        }
        Ok(())
    }

    fn first_match_kind(&self, context: &WindowContext) -> Option<ExclusionKind> {
        [
            ExclusionKind::Process,
            ExclusionKind::WindowTitle,
            ExclusionKind::Website,
        ]
        .into_iter()
        .find(|kind| {
            self.rules
                .iter()
                .any(|rule| rule.kind == *kind && rule_matches(rule, context))
        })
    }

    pub fn evaluate_window(&self, context: &WindowContext) -> PrivacyDecision {
        match self.first_match_kind(context) {
            None => PrivacyDecision::allow(),
            Some(ExclusionKind::Process) => PrivacyDecision::deny(REASON_PROCESS_EXCLUDED),
            Some(ExclusionKind::WindowTitle) => PrivacyDecision::deny(REASON_TITLE_EXCLUDED),
            Some(ExclusionKind::Website) => PrivacyDecision::deny(REASON_WEBSITE_EXCLUDED),
        }
    }

    pub fn evaluate_screen(
        &self,
        display_id: &str,
        all_windows: &[PrivacyWindow],
    ) -> ScreenPrivacyDecision {
        if display_id.trim().is_empty() {
            return ScreenPrivacyDecision::deny(
                display_id,
                GapReason::PrivacyUncertain,
                REASON_LOCATION_UNCERTAIN,
            );
        }
        let mut must_mask = false;
        let mut excluded = false;
        let mut uncertain: Option<&'static str> = None;
        for window in all_windows {
            if self.first_match_kind(&window.context).is_none() {
                continue;
            }
            match &window.visibility {
                WindowVisibility::Hidden | WindowVisibility::Minimized => {}
                WindowVisibility::Unknown => {
                    uncertain.get_or_insert(REASON_VISIBILITY_UNCERTAIN);
                }
                WindowVisibility::Visible {
                    display_ids,
                    masking_reliable,
                } => {
                    if display_ids.is_empty() {
                        uncertain.get_or_insert(REASON_LOCATION_UNCERTAIN);
                    } else if display_ids
                        .iter()
                        .any(|id| id == "*" || id.eq_ignore_ascii_case(display_id))
                    {
                        if *masking_reliable {
                            must_mask = true;
                        } else {
                            excluded = true;
                        }
                    }
                }
            }
        }
        if let Some(reason) = uncertain {
            return ScreenPrivacyDecision::deny(display_id, GapReason::PrivacyUncertain, reason);
        }
        if excluded {
            return ScreenPrivacyDecision::deny(
                display_id,
                GapReason::PrivacyExcluded,
                REASON_ACTIVE_WINDOW_EXCLUDED,
            );
        }
        if must_mask {
            ScreenPrivacyDecision::allow(display_id, true)
        } else {
            ScreenPrivacyDecision::allow(display_id, false)
        }
    }

    pub fn add_rule(&mut self, rule: ExclusionRule) -> CoreResult<()> {
        validate_rule(&rule)?;
        if self.rules.iter().any(|existing| existing.id == rule.id) {
            return Err(CoreError::InvalidInput("duplicate_rule_id".into()));
        }
        self.rules.push(rule);
        self.validate()
    }

    pub fn update_rule(&mut self, rule: ExclusionRule) -> CoreResult<()> {
        validate_rule(&rule)?;
        let position = self
            .rules
            .iter()
            .position(|existing| existing.id == rule.id)
            .ok_or_else(|| CoreError::NotFound("exclusion_rule_not_found".into()))?;
        let previous = std::mem::replace(&mut self.rules[position], rule);
        if let Err(error) = self.validate() {
            self.rules[position] = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn remove_rule(&mut self, id: &str) -> CoreResult<ExclusionRule> {
        let position = self
            .rules
            .iter()
            .position(|rule| rule.id == id)
            .ok_or_else(|| CoreError::NotFound("exclusion_rule_not_found".into()))?;
        Ok(self.rules.remove(position))
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> CoreResult<()> {
        let rule = self
            .rules
            .iter_mut()
            .find(|rule| rule.id == id)
            .ok_or_else(|| CoreError::NotFound("exclusion_rule_not_found".into()))?;
        rule.enabled = enabled;
        Ok(())
    }

    pub fn reset_defaults(&mut self) {
        self.rules = default_rules();
    }

    pub fn apply_template(&mut self, template_id: &str) -> CoreResult<usize> {
        let template = crate::rules::recommended_privacy_templates()
            .into_iter()
            .find(|entry| entry.id == template_id)
            .ok_or_else(|| CoreError::NotFound("privacy_template_not_found".into()))?;
        let mut next = self.rules.clone();
        let mut existing_ids: HashSet<String> = next.iter().map(|rule| rule.id.clone()).collect();
        let mut existing_patterns: HashSet<String> = next
            .iter()
            .map(|rule| format!("{:?}:{}", rule.kind, rule.pattern.trim().to_lowercase()))
            .collect();
        let mut added = 0_usize;
        for rule in template.rules {
            let key = format!("{:?}:{}", rule.kind, rule.pattern.trim().to_lowercase());
            if existing_ids.contains(&rule.id) || existing_patterns.contains(&key) {
                continue;
            }
            existing_ids.insert(rule.id.clone());
            existing_patterns.insert(key);
            next.push(rule);
            added += 1;
        }
        let candidate = Self { rules: next };
        candidate.validate()?;
        self.rules = candidate.rules;
        Ok(added)
    }

    pub fn load(path: &Path) -> CoreResult<Self> {
        let bytes = fs::read(path)?;
        let file: PolicyFile = serde_json::from_slice(&bytes)?;
        if file.schema_version != SCHEMA_VERSION {
            return Err(CoreError::InvalidInput(
                "unsupported_exclusion_policy_version".into(),
            ));
        }
        let policy = Self { rules: file.rules };
        policy.validate()?;
        Ok(policy)
    }

    pub fn load_or_default(path: &Path) -> CoreResult<Self> {
        match Self::load(path) {
            Ok(policy) => Ok(policy),
            Err(CoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::with_defaults())
            }
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        self.validate()?;
        let file = PolicyFile {
            schema_version: SCHEMA_VERSION,
            rules: self.rules.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        atomic_write(path, &bytes)
    }
}

fn validate_rule(rule: &ExclusionRule) -> CoreResult<()> {
    let valid_id = !rule.id.is_empty()
        && rule.id.len() <= 64
        && rule.id.as_bytes()[0].is_ascii_alphanumeric()
        && rule
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_id {
        return Err(CoreError::InvalidInput("invalid_rule_id".into()));
    }
    let pattern = rule.pattern.trim();
    let valid_pattern = !pattern.is_empty()
        && pattern.chars().count() <= 256
        && !pattern.chars().any(char::is_control)
        && pattern
            .chars()
            .any(|character| !matches!(character, '*' | '?' | ' '));
    if valid_pattern {
        Ok(())
    } else {
        Err(CoreError::InvalidInput("invalid_rule_pattern".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_template_is_idempotent_and_rejects_unknown_template() {
        let mut policy = ExclusionPolicy::with_defaults();
        let initial = policy.rules.len();
        let added = policy.apply_template("personal_im").expect("apply im");
        assert!(added >= 4);
        assert_eq!(policy.rules.len(), initial + added);
        assert!(
            !policy
                .evaluate_window(&WindowContext {
                    process: Some("WeChat.exe".to_owned()),
                    title: None,
                    website: None,
                })
                .allowed
        );

        let repeated = policy.apply_template("personal_im").expect("repeat im");
        assert_eq!(repeated, 0);
        assert_eq!(policy.rules.len(), initial + added);

        // Case-insensitive pattern deduplication skips rules whose pattern already exists.
        let mut custom = ExclusionPolicy::empty();
        custom
            .add_rule(ExclusionRule::new(
                "user-wechat",
                ExclusionKind::Process,
                "*WECHAT*",
                false,
            ))
            .unwrap();
        let custom_added = custom.apply_template("personal_im").expect("dedup im");
        assert_eq!(custom_added, 4);

        assert!(policy.apply_template("remote_desktop").is_ok());
        assert!(policy.apply_template("finance_auth").is_ok());
        assert!(matches!(
            policy.apply_template("unknown_tpl"),
            Err(CoreError::NotFound(_))
        ));
    }
}
