use thendock_core::RestoreAdapter;
use thendock_terminal_office::{
    AppProbe, ExcelAdapter, PowerPointAdapter, PowerShellAdapter, SystemAppProbe,
    WindowsTerminalAdapter, WordAdapter,
};

fn main() {
    let probe = SystemAppProbe;
    for app_id in [
        "powershell",
        "windows-terminal",
        "word",
        "excel",
        "powerpoint",
    ] {
        match probe.probe(app_id) {
            Ok(info) if info.installed => println!(
                "{app_id}\tinstalled=true\tsuite={}\tversion={}\tversion_source={}",
                info.office_suite
                    .map(|suite| suite.as_str())
                    .unwrap_or("n/a"),
                info.version.as_deref().unwrap_or("unknown"),
                info.version_source.as_deref().unwrap_or("unknown"),
            ),
            Ok(_) => println!("{app_id}\tinstalled=false\tversion=unknown"),
            Err(error) => println!("{app_id}\tprobe_error={error}"),
        }
    }
    let adapters: Vec<Box<dyn RestoreAdapter>> = vec![
        Box::new(PowerShellAdapter::system()),
        Box::new(WindowsTerminalAdapter::system()),
        Box::new(WordAdapter::system()),
        Box::new(ExcelAdapter::system()),
        Box::new(PowerPointAdapter::system()),
    ];
    for adapter in adapters {
        let capabilities = adapter.capabilities();
        println!(
            "capability\t{}\trecord={:?}\tsearch={:?}\treopen={:?}\tlocate={:?}\tnotes={}",
            adapter.adapter_id(),
            capabilities.record,
            capabilities.search,
            capabilities.reopen,
            capabilities.locate,
            capabilities.notes.as_deref().unwrap_or(""),
        );
    }
}
