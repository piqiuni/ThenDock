use thendock_resource::{
    FakeModule, LifecycleOperation, ManagedModule, ModuleManager, ModuleResources,
};

fn enabled_resources() -> ModuleResources {
    ModuleResources {
        listeners: 2,
        cache_bytes: 16 * 1024 * 1024,
        model_loaded: true,
        running_jobs: 3,
        private_working_set_mb: 64.0,
    }
}

#[test]
fn install_update_disable_uninstall_and_revoke_are_isolated_and_release_resources() {
    let mut manager = ModuleManager::new();
    manager
        .register(
            FakeModule::new("screen")
                .with_version("0.1.0")
                .with_resources(enabled_resources()),
        )
        .unwrap();
    manager
        .register(
            FakeModule::new("updater")
                .with_version("0.1.0")
                .with_failure(LifecycleOperation::Update, "update channel unavailable"),
        )
        .unwrap();
    manager
        .register(
            FakeModule::new("ocr")
                .with_version("0.1.0")
                .with_resources(enabled_resources())
                .with_failure(LifecycleOperation::Enable, "permission broker offline"),
        )
        .unwrap();
    manager
        .register(
            FakeModule::new("jammer")
                .with_version("0.1.0")
                .with_resources(enabled_resources())
                .with_failure(LifecycleOperation::Disable, "worker did not acknowledge"),
        )
        .unwrap();

    let installed = manager.install_all();
    assert_eq!(installed.len(), 4);
    assert!(installed.iter().all(|outcome| outcome.success));
    assert!(manager.snapshots().iter().all(|module| module.installed));

    let enabled = manager.enable_all();
    assert_eq!(enabled.len(), 4);
    let screen = enabled
        .iter()
        .find(|item| item.module_id == "screen")
        .unwrap();
    assert!(screen.success);
    assert_eq!(screen.resources_after.private_working_set_mb, 64.0);
    let ocr = enabled.iter().find(|item| item.module_id == "ocr").unwrap();
    assert!(!ocr.success);
    assert!(ocr
        .error
        .as_deref()
        .unwrap()
        .contains("permission broker offline"));
    assert!(!manager.snapshot("ocr").unwrap().enabled);
    assert!(manager.snapshot("screen").unwrap().enabled);
    assert!(manager.snapshot("jammer").unwrap().enabled);

    let updated = manager.update_all("0.2.0");
    let updater = updated
        .iter()
        .find(|item| item.module_id == "updater")
        .unwrap();
    assert!(!updater.success);
    assert!(updater
        .error
        .as_deref()
        .unwrap()
        .contains("update channel unavailable"));
    assert_eq!(manager.snapshot("updater").unwrap().version, "0.1.0");
    assert_eq!(manager.snapshot("screen").unwrap().version, "0.2.0");
    assert_eq!(manager.snapshot("ocr").unwrap().version, "0.2.0");
    assert_eq!(manager.total_resources().private_working_set_mb, 152.0);
    assert_eq!(manager.total_resources().listeners, 5);
    assert_eq!(manager.total_resources().running_jobs, 7);
    assert!(manager.total_resources().model_loaded);

    let disabled = manager.disable_all();
    assert_eq!(disabled.len(), 4);
    let screen = disabled
        .iter()
        .find(|item| item.module_id == "screen")
        .unwrap();
    assert!(screen.success);
    assert_eq!(screen.cancelled_jobs, 3);
    assert_eq!(screen.listeners_stopped, 2);
    assert_eq!(screen.cache_bytes_released, 16 * 1024 * 1024);
    assert!(screen.model_unloaded);
    assert!(screen.resources_after.is_released());
    let jammer = disabled
        .iter()
        .find(|item| item.module_id == "jammer")
        .unwrap();
    assert!(!jammer.success);
    assert!(jammer
        .error
        .as_deref()
        .unwrap()
        .contains("worker did not acknowledge"));
    assert!(jammer.resources_after.is_released());
    assert!(jammer.model_unloaded);
    assert!(manager.total_resources().is_released());
    assert!(manager.snapshots().iter().all(|module| !module.enabled));

    let reenabled = manager.enable_all();
    assert_eq!(reenabled.iter().filter(|item| item.success).count(), 3);
    let uninstalled = manager.uninstall_all();
    let screen = uninstalled
        .iter()
        .find(|item| item.module_id == "screen")
        .unwrap();
    assert!(screen.success);
    assert_eq!(screen.cancelled_jobs, 3);
    assert_eq!(screen.listeners_stopped, 2);
    assert!(screen.model_unloaded);
    assert!(screen.resources_after.is_released());
    assert!(manager.total_resources().is_released());
    assert!(manager
        .snapshots()
        .iter()
        .all(|module| !module.installed && !module.enabled && !module.permission_granted));

    manager.install("screen").unwrap();
    let denied = manager.enable("screen").unwrap();
    assert!(!denied.success);
    assert!(denied.error.as_deref().unwrap().contains("permission"));
    assert_eq!(manager.history().len(), 4 * 6 + 2);

    let mut revocation = ModuleManager::new();
    revocation
        .register(
            FakeModule::new("screen")
                .with_version("0.1.0")
                .with_resources(enabled_resources()),
        )
        .unwrap();
    assert!(revocation.install("screen").unwrap().success);
    assert!(revocation.enable("screen").unwrap().success);
    let revoked = revocation.revoke_permission("screen").unwrap();
    assert!(revoked.success);
    assert!(revoked.model_unloaded);
    assert!(revoked.resources_after.is_released());
    assert!(!revocation.snapshot("screen").unwrap().permission_granted);
    let denied = revocation.enable("screen").unwrap();
    assert!(!denied.success);
    assert!(denied.error.as_deref().unwrap().contains("permission"));
    assert_eq!(revocation.history().len(), 4);
}

#[test]
fn registration_validation_and_resource_release_predicate_are_strict() {
    let mut manager = ModuleManager::new();
    assert!(manager.register(FakeModule::new("")).is_err());
    assert!(manager.register(FakeModule::new(" padded ")).is_err());
    manager.register(FakeModule::new("ok")).unwrap();
    assert!(manager.register(FakeModule::new("ok")).is_err());
    assert!(manager.contains("ok"));
    assert_eq!(manager.module_ids(), vec!["ok".to_owned()]);
    assert!(manager.snapshot("missing").is_none());
    assert!(manager.install("missing").is_err());

    assert!(ModuleResources::default().is_released());
    let retained = ModuleResources {
        listeners: 1,
        ..Default::default()
    };
    assert!(!retained.is_released());
    let negative = ModuleResources {
        private_working_set_mb: -1.0,
        ..Default::default()
    };
    assert!(!negative.is_released());
    let nan_value = ModuleResources {
        private_working_set_mb: f64::NAN,
        ..Default::default()
    };
    assert!(!nan_value.is_released());

    let mut fake = FakeModule::new("fake").with_enabled().with_permission(true);
    assert!(fake.installed() && fake.enabled() && fake.permission_granted());
    fake.release_resources();
    assert!(fake.resources().is_released());
    assert!(!fake.enabled());
}
