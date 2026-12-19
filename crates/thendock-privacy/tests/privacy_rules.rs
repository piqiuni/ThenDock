use tempfile::tempdir;
use thendock_core::{ExclusionKind, ExclusionRule, GapReason};
use thendock_privacy::{
    ExclusionPolicy, InputCollectionPolicy, PrivacyWindow, WindowContext, WindowVisibility,
};

fn context(process: Option<&str>, title: Option<&str>, website: Option<&str>) -> WindowContext {
    WindowContext {
        process: process.map(str::to_owned),
        title: title.map(str::to_owned),
        website: website.map(str::to_owned),
    }
}

#[test]
fn defaults_block_password_managers_private_windows_and_sensitive_pages() {
    let policy = ExclusionPolicy::default();
    let cases = [
        context(Some(r"C:\Synthetic\KeePassXC.exe"), None, None),
        context(None, Some("Synthetic - InPrivate"), None),
        context(None, Some("New Incognito tab"), None),
        context(None, Some("Synthetic 无痕窗口"), None),
        context(None, None, Some("https://accounts.example.test/security")),
        context(None, None, Some("login.example.test")),
        context(
            None,
            None,
            Some("https://shop.example.test/checkout/step-2"),
        ),
    ];
    for case in cases {
        let decision = policy.evaluate_window(&case);
        assert!(!decision.allowed, "expected exclusion for {case:?}");
        assert!(decision
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("privacy_excluded.")));
    }
    let benign = context(
        Some(r"C:\Synthetic\editor.exe"),
        Some("Quarterly architecture notes"),
        Some("https://docs.example.test/guide"),
    );
    assert!(policy.evaluate_window(&benign).allowed);
}

#[test]
fn custom_rules_are_case_insensitive_and_support_crud() {
    let mut policy = ExclusionPolicy::empty();
    policy
        .add_rule(ExclusionRule::new(
            "rule-process",
            ExclusionKind::Process,
            "*SyntheticVault*",
            false,
        ))
        .unwrap();
    let matched = context(Some(r"D:\Tools\syntheticvault-helper.exe"), None, None);
    assert!(!policy.evaluate_window(&matched).allowed);
    policy.set_enabled("rule-process", false).unwrap();
    assert!(policy.evaluate_window(&matched).allowed);
    let updated = ExclusionRule::new(
        "rule-process",
        ExclusionKind::Process,
        "not-present.exe",
        false,
    );
    policy.update_rule(updated).unwrap();
    assert!(policy.evaluate_window(&matched).allowed);
    let removed = policy.remove_rule("rule-process").unwrap();
    assert_eq!(removed.id, "rule-process");
    assert!(policy.rules.is_empty());
    assert!(matches!(
        policy.add_rule(ExclusionRule::new(
            "wild",
            ExclusionKind::WindowTitle,
            "*",
            false,
        )),
        Err(thendock_core::CoreError::InvalidInput(_))
    ));
}

#[test]
fn policy_json_persistence_roundtrips_and_rejects_invalid_files() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("synthetic-policy.json");
    let mut policy = ExclusionPolicy::default();
    policy
        .add_rule(ExclusionRule::new(
            "rule-website",
            ExclusionKind::Website,
            "*/synthetic-ledger/*",
            false,
        ))
        .unwrap();
    policy.save(&path).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"schema_version\": 1"));
    let loaded = ExclusionPolicy::load(&path).unwrap();
    assert_eq!(loaded, policy);
    let missing = ExclusionPolicy::load_or_default(&directory.path().join("missing.json")).unwrap();
    assert!(missing.rules.iter().any(|rule| rule.builtin));
    std::fs::write(
        &path,
        b"{\"schema_version\":1,\"rules\":[{\"id\":\"\",\"kind\":\"process\",\"pattern\":\"*\"}]}",
    )
    .unwrap();
    assert!(ExclusionPolicy::load(&path).is_err());
}

#[test]
fn screen_decisions_check_all_windows_and_never_leak_sensitive_text() {
    let policy = ExclusionPolicy::default();
    let title = "TOP-SECRET-TITLE-9472 - Payment";
    let website = "https://checkout.example.test/TOP-SECRET-URL-8811";
    let process = r"C:\Synthetic\keepass-TOP-SECRET-PROCESS-3301.exe";
    let sensitive = PrivacyWindow {
        window_id: Some("window-secret-id".into()),
        context: context(Some(process), Some(title), Some(website)),
        visibility: WindowVisibility::Visible {
            display_ids: vec!["screen-a".into()],
            masking_reliable: false,
        },
    };
    let decision = policy.evaluate_screen("screen-a", std::slice::from_ref(&sensitive));
    assert!(!decision.allowed);
    assert_eq!(decision.gap_reason, Some(GapReason::PrivacyExcluded));
    let serialized = serde_json::to_string(&decision).unwrap();
    for secret in [title, website, process, "window-secret-id"] {
        assert!(!serialized.contains(secret));
    }
    assert!(policy.evaluate_screen("screen-b", &[sensitive]).allowed);
}

#[test]
fn masking_and_visibility_uncertainty_have_safe_reasons() {
    let policy = ExclusionPolicy::default();
    let visible = |masking_reliable, display_ids: Vec<String>| PrivacyWindow {
        window_id: None,
        context: context(None, Some("InPrivate"), None),
        visibility: WindowVisibility::Visible {
            display_ids,
            masking_reliable,
        },
    };
    let masked = policy.evaluate_screen("screen-a", &[visible(true, vec!["screen-a".into()])]);
    assert!(masked.allowed);
    assert!(masked.must_mask);
    let no_location = policy.evaluate_screen("screen-a", &[visible(false, vec![])]);
    assert!(!no_location.allowed);
    assert_eq!(no_location.gap_reason, Some(GapReason::PrivacyUncertain));
    let unknown = PrivacyWindow {
        window_id: None,
        context: context(None, Some("InPrivate"), None),
        visibility: WindowVisibility::Unknown,
    };
    let uncertain = policy.evaluate_screen("screen-a", &[unknown]);
    assert_eq!(uncertain.gap_reason, Some(GapReason::PrivacyUncertain));
    let hidden = PrivacyWindow {
        window_id: None,
        context: context(None, Some("InPrivate"), None),
        visibility: WindowVisibility::Hidden,
    };
    assert!(policy.evaluate_screen("screen-a", &[hidden]).allowed);
}

#[test]
fn default_input_policy_never_records_keyboard_or_reads_clipboard() {
    let standard = InputCollectionPolicy::default();
    assert!(!standard.records_global_keyboard());
    assert!(!standard.reads_clipboard());
    let opted_in = InputCollectionPolicy::with_clipboard_opt_in(true);
    assert!(!opted_in.records_global_keyboard());
    assert!(opted_in.reads_clipboard());
    let serialized = serde_json::to_string(&InputCollectionPolicy::standard()).unwrap();
    assert_eq!(
        serde_json::from_str::<InputCollectionPolicy>(&serialized).unwrap(),
        standard
    );
}
