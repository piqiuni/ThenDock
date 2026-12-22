use tempfile::TempDir;
use thendock_app::{AppConfig, AppRuntime};
use thendock_resource::{ModuleBlockReason, ResourceModule};
use thendock_ui::UiModuleProvider;

#[test]
fn production_ui_provider_reflects_cross_process_modules_and_recovers_fail_closed() {
    let temp = TempDir::new().expect("temporary data directory");
    let config = AppConfig::isolated(temp.path().join("data"))
        .with_passphrase("synthetic-ui-module-provider-passphrase", true);
    let first = AppRuntime::open(config.clone()).expect("open first runtime");
    let second = AppRuntime::open(config).expect("open second runtime");

    let initial = UiModuleProvider::module_state(&second).expect("initial module state");
    assert!(!initial.fail_closed);
    assert!(initial
        .effective_modules
        .contains(&ResourceModule::Activity));
    assert!(initial
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    assert!(!initial.configured_modules.contains(&ResourceModule::Ocr));

    let changed = UiModuleProvider::set_module_enabled(&first, ResourceModule::Activity, false)
        .expect("disable activity through UI provider");
    assert!(!changed
        .configured_modules
        .contains(&ResourceModule::Activity));
    assert!(changed
        .dependency_blocked_modules
        .contains_key(&ResourceModule::ScreenCapture));

    let observed = UiModuleProvider::module_state(&second).expect("cross-process module state");
    assert!(!observed
        .configured_modules
        .contains(&ResourceModule::Activity));
    assert!(!observed
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    let availability = observed.availability(ResourceModule::ScreenCapture);
    assert!(!availability.allowed);
    assert!(availability.reasons.iter().any(|reason| {
        matches!(
            reason,
            ModuleBlockReason::DependencyDisabled { dependencies }
                if dependencies == &vec![ResourceModule::Activity]
        )
    }));

    let stats = UiModuleProvider::resource_stats(&second).expect("resource stats");
    assert_eq!(stats.store.observations, 0);
    assert_eq!(stats.store.visual_evidence, 0);
    assert_eq!(stats.store.gaps, 0);
    assert!(!stats.runtime.scheduler_running);
    assert_eq!(stats.runtime.open_sessions, 0);
    assert_eq!(stats.runtime.buffered_frame_bytes, 0);

    let policy_dir = first.config().data_dir.join("policy");
    let record = std::fs::read_dir(&policy_dir)
        .expect("policy directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|value| value.to_str()) == Some("tdj"))
        .expect("encrypted module record");
    let mut bytes = std::fs::read(&record).expect("read encrypted module record");
    *bytes.last_mut().expect("encrypted module bytes") ^= 1;
    std::fs::write(&record, bytes).expect("corrupt synthetic module record");

    let corrupted = UiModuleProvider::module_state(&second).expect("fail-closed snapshot");
    assert!(corrupted.fail_closed);
    assert!(corrupted.effective_modules.is_empty());
    assert!(corrupted
        .availability(ResourceModule::Activity)
        .reasons
        .iter()
        .any(|reason| matches!(reason, ModuleBlockReason::ConfigurationUnavailable)));
    assert!(
        UiModuleProvider::set_module_enabled(&second, ResourceModule::Activity, true).is_err(),
        "implicit toggles must not repair corrupt configuration"
    );

    let reset = UiModuleProvider::reset_modules(&second).expect("explicit default reset");
    assert!(!reset.fail_closed);
    assert!(reset.effective_modules.contains(&ResourceModule::Activity));
    assert!(reset
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
    assert!(reset.effective_modules.contains(&ResourceModule::Mcp));
    assert!(!reset.configured_modules.contains(&ResourceModule::Ocr));

    let reflected = UiModuleProvider::module_state(&first).expect("reset seen cross-process");
    assert!(!reflected.fail_closed);
    assert!(reflected
        .effective_modules
        .contains(&ResourceModule::ScreenCapture));
}
