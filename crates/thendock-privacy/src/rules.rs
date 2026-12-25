use serde::{Deserialize, Serialize};
use thendock_core::{ExclusionKind, ExclusionRule, GapReason};

pub const REASON_PROCESS_EXCLUDED: &str = "privacy_excluded.process";
pub const REASON_TITLE_EXCLUDED: &str = "privacy_excluded.window_title";
pub const REASON_WEBSITE_EXCLUDED: &str = "privacy_excluded.website";
pub const REASON_ACTIVE_WINDOW_EXCLUDED: &str = "privacy_excluded.visible_sensitive_window";
pub const REASON_MASKING_UNCERTAIN: &str = "privacy_uncertain.masking_not_guaranteed";
pub const REASON_VISIBILITY_UNCERTAIN: &str = "privacy_uncertain.window_visibility";
pub const REASON_LOCATION_UNCERTAIN: &str = "privacy_uncertain.window_location";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WindowVisibility {
    Visible {
        #[serde(default)]
        display_ids: Vec<String>,
        #[serde(default)]
        masking_reliable: bool,
    },
    Minimized,
    Hidden,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub context: WindowContext,
    #[serde(default)]
    pub visibility: WindowVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenPrivacyDecision {
    pub display_id: String,
    pub allowed: bool,
    pub must_mask: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap_reason: Option<GapReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ScreenPrivacyDecision {
    pub(crate) fn allow(display_id: &str, must_mask: bool) -> Self {
        Self {
            display_id: display_id.to_owned(),
            allowed: true,
            must_mask,
            gap_reason: None,
            reason: None,
        }
    }

    pub(crate) fn deny(display_id: &str, gap_reason: GapReason, reason: &str) -> Self {
        Self {
            display_id: display_id.to_owned(),
            allowed: false,
            must_mask: false,
            gap_reason: Some(gap_reason),
            reason: Some(reason.to_owned()),
        }
    }
}

fn fold(value: &str) -> String {
    value.chars().flat_map(char::to_lowercase).collect()
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = fold(pattern).chars().collect();
    let text: Vec<char> = fold(text).chars().collect();
    let (mut p, mut t) = (0_usize, 0_usize);
    let mut star = None;
    let mut retry = 0_usize;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            retry = t;
            p += 1;
        } else if let Some(star_index) = star {
            retry += 1;
            t = retry;
            p = star_index + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn pattern_matches(pattern: &str, value: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern, value)
    } else {
        fold(value).contains(&fold(pattern))
    }
}

fn process_candidates(value: &str) -> Vec<&str> {
    let trimmed = value.trim();
    let basename = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if basename.is_empty() || basename == trimmed {
        vec![trimmed]
    } else {
        vec![trimmed, basename]
    }
}

fn website_host(value: &str) -> &str {
    let trimmed = value.trim();
    let without_scheme = trimmed
        .find("://")
        .map(|index| &trimmed[index + 3..])
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    host.split(':').next().unwrap_or(host)
}

pub fn rule_matches(rule: &ExclusionRule, context: &WindowContext) -> bool {
    if !rule.enabled {
        return false;
    }
    match rule.kind {
        ExclusionKind::Process => context.process.as_deref().is_some_and(|value| {
            process_candidates(value)
                .into_iter()
                .any(|candidate| pattern_matches(&rule.pattern, candidate))
        }),
        ExclusionKind::WindowTitle => context
            .title
            .as_deref()
            .is_some_and(|value| pattern_matches(&rule.pattern, value)),
        ExclusionKind::Website => context.website.as_deref().is_some_and(|value| {
            pattern_matches(&rule.pattern, value)
                || pattern_matches(&rule.pattern, website_host(value))
        }),
    }
}

fn builtin(id: &str, kind: ExclusionKind, pattern: &str) -> ExclusionRule {
    ExclusionRule::new(id, kind, pattern, true)
}

fn default_process_rules() -> Vec<ExclusionRule> {
    [
        ("builtin-process-1password", "*1password*"),
        ("builtin-process-bitwarden", "*bitwarden*"),
        ("builtin-process-keepass", "*keepass*"),
        ("builtin-process-lastpass", "*lastpass*"),
        ("builtin-process-dashlane", "*dashlane*"),
        ("builtin-process-nordpass", "*nordpass*"),
        ("builtin-process-protonpass", "*protonpass*"),
        ("builtin-process-enpass", "*enpass*"),
        ("builtin-process-keeper", "*keeper.exe"),
        ("builtin-process-password-manager", "*password*manager*"),
        ("builtin-process-credential-manager", "*credential*manager*"),
    ]
    .into_iter()
    .map(|(id, pattern)| builtin(id, ExclusionKind::Process, pattern))
    .collect()
}

fn default_title_rules() -> Vec<ExclusionRule> {
    [
        ("builtin-title-incognito", "*incognito*"),
        ("builtin-title-inprivate", "*inprivate*"),
        ("builtin-title-private-browsing", "*private browsing*"),
        ("builtin-title-private-window", "*private window*"),
        ("builtin-title-wuhen", "*无痕*"),
        ("builtin-title-yinsi-liulan", "*隐私浏览*"),
        ("builtin-title-yinsi-chuangkou", "*隐私窗口*"),
        ("builtin-title-simi-liulan", "*私密浏览*"),
        ("builtin-title-secret-mode", "*secret mode*"),
        ("builtin-title-sign-in", "*sign in*"),
        ("builtin-title-log-in", "*log in*"),
        ("builtin-title-checkout", "*checkout*"),
        ("builtin-title-payment", "*payment*"),
        ("builtin-title-mima", "*密码*"),
        ("builtin-title-denglu", "*登录*"),
        ("builtin-title-zhifu", "*支付*"),
        ("builtin-title-fukuan", "*付款*"),
    ]
    .into_iter()
    .map(|(id, pattern)| builtin(id, ExclusionKind::WindowTitle, pattern))
    .collect()
}

fn default_website_rules() -> Vec<ExclusionRule> {
    [
        ("builtin-site-accounts", "*://accounts.*"),
        ("builtin-site-login", "*://login.*"),
        ("builtin-site-signin", "*://signin.*"),
        ("builtin-host-accounts", "accounts.*"),
        ("builtin-host-login", "login.*"),
        ("builtin-host-signin", "signin.*"),
        ("builtin-site-login-path", "*/login*"),
        ("builtin-site-signin-path", "*/signin*"),
        ("builtin-site-sign-in-path", "*/sign-in*"),
        ("builtin-site-checkout", "*/checkout*"),
        ("builtin-site-payment", "*/payment*"),
        ("builtin-site-billing", "*/billing*"),
        ("builtin-site-password", "*/password*"),
        ("builtin-site-security", "*/account/security*"),
        ("builtin-site-token", "*token=*"),
        ("builtin-site-secret", "*secret=*"),
    ]
    .into_iter()
    .map(|(id, pattern)| builtin(id, ExclusionKind::Website, pattern))
    .collect()
}

pub fn default_rules() -> Vec<ExclusionRule> {
    let mut rules = default_process_rules();
    rules.extend(default_title_rules());
    rules.extend(default_website_rules());
    rules
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyRuleTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub rules: Vec<ExclusionRule>,
}

fn template_rule(id: &str, kind: ExclusionKind, pattern: &str) -> ExclusionRule {
    ExclusionRule::new(id, kind, pattern, false)
}

pub fn recommended_privacy_templates() -> Vec<PrivacyRuleTemplate> {
    vec![
        PrivacyRuleTemplate {
            id: "personal_im".to_owned(),
            name: "个人聊天与社交通讯".to_owned(),
            description: "排除微信、QQ、Discord、Telegram 等个人即时通讯客户端".to_owned(),
            rules: vec![
                template_rule("tpl-im-wechat", ExclusionKind::Process, "*wechat*"),
                template_rule("tpl-im-weixin", ExclusionKind::Process, "*weixin*"),
                template_rule("tpl-im-qq", ExclusionKind::Process, "*qq.exe"),
                template_rule("tpl-im-discord", ExclusionKind::Process, "*discord*"),
                template_rule("tpl-im-telegram", ExclusionKind::Process, "*telegram*"),
            ],
        },
        PrivacyRuleTemplate {
            id: "remote_desktop".to_owned(),
            name: "远程桌面与内网穿透".to_owned(),
            description: "排除向日葵、ToDesk、RustDesk、UU 远程与零信任客户端".to_owned(),
            rules: vec![
                template_rule("tpl-remote-sunlogin", ExclusionKind::Process, "*sunlogin*"),
                template_rule("tpl-remote-todesk", ExclusionKind::Process, "*todesk*"),
                template_rule("tpl-remote-rustdesk", ExclusionKind::Process, "*rustdesk*"),
                template_rule("tpl-remote-uu", ExclusionKind::Process, "*uuremote*"),
                template_rule("tpl-remote-atrust", ExclusionKind::Process, "*atrust*"),
            ],
        },
        PrivacyRuleTemplate {
            id: "finance_auth".to_owned(),
            name: "银行支付与双因素认证".to_owned(),
            description: "排除网上银行、支付宝、验证码与身份验证器窗口或站点".to_owned(),
            rules: vec![
                template_rule(
                    "tpl-fin-bank-title",
                    ExclusionKind::WindowTitle,
                    "*网上银行*",
                ),
                template_rule(
                    "tpl-fin-alipay-site",
                    ExclusionKind::Website,
                    "*alipay.com*",
                ),
                template_rule("tpl-fin-2fa-title", ExclusionKind::WindowTitle, "*验证码*"),
                template_rule(
                    "tpl-fin-otp-title",
                    ExclusionKind::WindowTitle,
                    "*authenticator*",
                ),
            ],
        },
    ]
}

/// Capture input boundaries. Global keyboard capture is never offered, and
/// clipboard access requires an explicit caller opt-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCollectionPolicy {
    #[serde(default)]
    clipboard_opt_in: bool,
}

impl InputCollectionPolicy {
    pub const fn standard() -> Self {
        Self {
            clipboard_opt_in: false,
        }
    }

    pub const fn with_clipboard_opt_in(enabled: bool) -> Self {
        Self {
            clipboard_opt_in: enabled,
        }
    }

    pub const fn records_global_keyboard(&self) -> bool {
        false
    }

    pub const fn reads_clipboard(&self) -> bool {
        self.clipboard_opt_in
    }
}
