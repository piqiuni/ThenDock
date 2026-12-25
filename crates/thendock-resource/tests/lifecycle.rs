use thendock_resource::{
    DataOrigin, FakeModule, LifecycleOperation, ManagedModule, ModuleLifecyclePhase,
    ModuleLifecycleReport, ModuleManager, ModuleResourceObservation, ModuleResources,
    ResourceModule,
};

fn enabled_resources() -> ModuleResources {
    ModuleResources {
        listeners: 2,
        cache_bytes: 16 * 1024 * 1024,
        model_loaded: true,
        running_jobs: 3,
        private_working_set_mb: 64.0,
        cpu_pct: 1.25,
        threads: 4,
        handles: 42,
        disk_write_bytes: 8192,
        buffered_bytes: 2048,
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
    assert!(manager.total_resources().cpu_pct > 0.0);
    assert!(manager.total_resources().threads > 0);
    assert!(manager.total_resources().handles > 0);
    assert!(manager.total_resources().disk_write_bytes > 0);
    assert!(manager.total_resources().buffered_bytes > 0);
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
fn synthetic_module_lifecycle_report_requires_every_phase_and_zero_closed_resources() {
    let module = ResourceModule::Ocr;
    let observation =
        |phase, private_working_set_mb, cpu_pct, threads, handles, listeners, buffered_bytes| {
            ModuleResourceObservation {
                module,
                phase,
                data_origin: DataOrigin::Synthetic,
                private_working_set_mb,
                cpu_pct,
                threads,
                handles,
                listeners,
                disk_write_bytes: if private_working_set_mb == 0.0 {
                    0
                } else {
                    4096
                },
                buffered_bytes,
                resumed: private_working_set_mb > 0.0,
                unreturned_reason: None,
            }
        };
    let complete = ModuleLifecycleReport::evaluate(
        module,
        DataOrigin::Synthetic,
        vec![
            observation(ModuleLifecyclePhase::ClosedBaseline, 0.0, 0.0, 0, 0, 0, 0),
            observation(ModuleLifecyclePhase::Enabled, 32.0, 0.8, 3, 24, 1, 4096),
            observation(ModuleLifecyclePhase::Stable, 33.0, 0.2, 3, 25, 1, 2048),
            observation(ModuleLifecyclePhase::Disabled, 0.0, 0.0, 0, 0, 0, 0),
            observation(ModuleLifecyclePhase::RepeatCycle, 0.0, 0.0, 0, 0, 0, 0),
        ],
    );
    assert!(complete.passed);
    assert!(complete
        .limitations
        .iter()
        .any(|line| line.contains("not Windows resource measurements")));
    assert_eq!(complete.observations.len(), 5);

    let retained = ModuleLifecycleReport::evaluate(
        module,
        DataOrigin::Synthetic,
        vec![
            observation(ModuleLifecyclePhase::ClosedBaseline, 1.0, 0.0, 0, 0, 0, 0),
            observation(ModuleLifecyclePhase::Enabled, 32.0, 0.8, 3, 24, 1, 4096),
            observation(ModuleLifecyclePhase::Stable, 33.0, 0.2, 3, 25, 1, 2048),
            observation(ModuleLifecyclePhase::Disabled, 0.0, 0.0, 0, 0, 0, 0),
            observation(ModuleLifecyclePhase::RepeatCycle, 0.0, 0.0, 0, 0, 0, 0),
        ],
    );
    assert!(!retained.passed);
}

#[test]
fn synthetic_lifecycle_matrix_covers_every_runtime_module() {
    for (index, module) in ResourceModule::ALL.into_iter().enumerate() {
        let enabled = ModuleResources {
            listeners: 1,
            cache_bytes: 1024 * 1024,
            model_loaded: matches!(module, ResourceModule::Ocr),
            running_jobs: 1,
            private_working_set_mb: 8.0 + index as f64,
            cpu_pct: 0.1 + index as f64 / 10.0,
            threads: 1 + index,
            handles: 8 + index,
            disk_write_bytes: 1024,
            buffered_bytes: 512,
        };
        let mut manager = ModuleManager::new();
        manager
            .register(
                FakeModule::new(module.as_str())
                    .with_installed()
                    .with_resources(enabled.clone()),
            )
            .unwrap();
        let first_enable = manager.enable(module.as_str()).unwrap();
        assert!(first_enable.success);
        let stable = manager.snapshot(module.as_str()).unwrap().resources;
        assert_eq!(stable, enabled);
        let first_disable = manager.disable(module.as_str()).unwrap();
        assert!(first_disable.success);
        assert!(first_disable.resources_after.is_released());
        assert!(manager.enable(module.as_str()).unwrap().success);
        let repeat_close = manager.disable(module.as_str()).unwrap();
        assert!(repeat_close.success);
        assert!(repeat_close.resources_after.is_released());

        let closed = ModuleResources::default();
        let observation = |phase, resources: &ModuleResources, resumed| ModuleResourceObservation {
            module,
            phase,
            data_origin: DataOrigin::Synthetic,
            private_working_set_mb: resources.private_working_set_mb,
            cpu_pct: resources.cpu_pct,
            threads: resources.threads,
            handles: resources.handles,
            listeners: resources.listeners,
            disk_write_bytes: resources.disk_write_bytes,
            buffered_bytes: resources.buffered_bytes,
            resumed,
            unreturned_reason: None,
        };
        let report = ModuleLifecycleReport::evaluate(
            module,
            DataOrigin::Synthetic,
            vec![
                observation(ModuleLifecyclePhase::ClosedBaseline, &closed, false),
                observation(
                    ModuleLifecyclePhase::Enabled,
                    &first_enable.resources_after,
                    true,
                ),
                observation(ModuleLifecyclePhase::Stable, &stable, true),
                observation(
                    ModuleLifecyclePhase::Disabled,
                    &first_disable.resources_after,
                    false,
                ),
                observation(
                    ModuleLifecyclePhase::RepeatCycle,
                    &repeat_close.resources_after,
                    false,
                ),
            ],
        );
        assert!(
            report.passed,
            "synthetic lifecycle failed for {}",
            module.as_str()
        );
    }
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
