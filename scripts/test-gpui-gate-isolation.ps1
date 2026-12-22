$ErrorActionPreference = 'Stop'

function Invoke-CargoTree {
    param([Parameter(Mandatory)][string[]]$Arguments)

    $output = & cargo @Arguments 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($Arguments -join ' ') failed: $($output -join [Environment]::NewLine)"
    }
    return @($output | ForEach-Object { [string]$_ })
}

$trayGraph = Invoke-CargoTree -Arguments @(
    'tree', '--locked', '--offline', '-p', 'thendock-app', '--edges', 'normal', '--prefix', 'none'
)
if ($trayGraph -match '(?m)(^|\s)(gpui($|[-_ ])|wry\s|tao\s|webview2)') {
    throw 'thendock-app dependency graph unexpectedly contains a desktop UI or GPU dependency.'
}

$prototypeGraph = (Invoke-CargoTree -Arguments @(
    'tree', '--locked', '--offline', '-p', 'thendock-ui-gpui', '--edges', 'normal', '--prefix', 'none'
)) -join [Environment]::NewLine

foreach ($required in @(
    'gpui v0.3.0',
    'gpui_platform v0.3.0',
    'gpui-component v1.1.0',
    'gpui-base v1.1.0'
)) {
    if ($prototypeGraph -notmatch [regex]::Escape($required)) {
        throw "prototype dependency graph is missing pinned dependency: $required"
    }
}

$fallbackGraph = (Invoke-CargoTree -Arguments @(
    'tree', '--locked', '--offline', '-p', 'thendock-ui-webview', '--edges', 'normal', '--prefix', 'none'
)) -join [Environment]::NewLine

foreach ($required in @('wry v0.57.4', 'tao v0.37.3', 'webview2-com v0.39.')) {
    if ($fallbackGraph -notmatch [regex]::Escape($required)) {
        throw "fallback dependency graph is missing pinned dependency: $required"
    }
}

Write-Output 'PASS: tray composition root stays free of GPUI/GPU UI dependencies; prototype pins GPUI 0.3.0 and GPUI Component 1.1.0.'
Write-Output 'PASS: fallback shell pins wry 0.57.4 / tao 0.37.3 with WebView2; neither UI dependency is reachable from the tray binary.'
