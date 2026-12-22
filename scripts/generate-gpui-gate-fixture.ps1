param(
    [Parameter()]
    [string]$OutputPath = (Join-Path $PSScriptRoot '..\crates\thendock-ui-gpui\assets\gate-fixture.png')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$resolved = [IO.Path]::GetFullPath($OutputPath)
$directory = [IO.Path]::GetDirectoryName($resolved)
[IO.Directory]::CreateDirectory($directory) | Out-Null

$bitmap = [System.Drawing.Bitmap]::new(640, 360)
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
try {
    $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    $graphics.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $graphics.Clear([System.Drawing.Color]::FromArgb(248, 250, 252))

    $cell = 20
    for ($y = 0; $y -lt 360; $y += $cell) {
        for ($x = 0; $x -lt 640; $x += $cell) {
            if ((($x / $cell) + ($y / $cell)) % 2 -eq 0) {
                $brush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(224, 231, 239))
                try {
                    $graphics.FillRectangle($brush, $x, $y, $cell, $cell)
                } finally {
                    $brush.Dispose()
                }
            }
        }
    }

    $bars = @(
        @{ Color = [System.Drawing.Color]::FromArgb(15, 118, 110); X = 28; Width = 120 },
        @{ Color = [System.Drawing.Color]::FromArgb(217, 119, 6); X = 164; Width = 120 },
        @{ Color = [System.Drawing.Color]::FromArgb(37, 99, 235); X = 300; Width = 120 },
        @{ Color = [System.Drawing.Color]::FromArgb(190, 24, 93); X = 436; Width = 120 }
    )
    foreach ($bar in $bars) {
        $brush = [System.Drawing.SolidBrush]::new($bar.Color)
        try {
            $graphics.FillRectangle($brush, $bar.X, 28, $bar.Width, 34)
        } finally {
            $brush.Dispose()
        }
    }

    $yahei = [System.Drawing.FontFamily]::Families |
        Where-Object { $_.Name -eq 'Microsoft YaHei UI' } |
        Select-Object -First 1
    $fontFamily = if ($null -ne $yahei) {
        'Microsoft YaHei UI'
    } else {
        [System.Drawing.FontFamily]::GenericSansSerif.Name
    }
    $titleFont = [System.Drawing.Font]::new($fontFamily, 34, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $bodyFont = [System.Drawing.Font]::new($fontFamily, 21, [System.Drawing.FontStyle]::Regular, [System.Drawing.GraphicsUnit]::Pixel)
    $ink = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(15, 23, 42))
    $muted = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(51, 65, 85))
    try {
        $graphics.DrawString('中文字体与合成 PNG 缩放门槛', $titleFont, $ink, 28, 88)
        $graphics.DrawString('ThenDock 125% / 150% / 200% DPI 检查', $bodyFont, $muted, 28, 142)
        $graphics.DrawString('Sharp edges: 1px grid / small text / distinct colors', $bodyFont, $muted, 28, 180)
        $graphics.DrawString('合成测试图片，不含任何真实屏幕内容。', $bodyFont, $muted, 28, 218)
    } finally {
        $titleFont.Dispose()
        $bodyFont.Dispose()
        $ink.Dispose()
        $muted.Dispose()
    }

    $stream = [IO.File]::Open(
        $resolved,
        [IO.FileMode]::Create,
        [IO.FileAccess]::Write,
        [IO.FileShare]::None
    )
    try {
        $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
        $stream.Flush($true)
    } finally {
        $stream.Dispose()
    }
} finally {
    $graphics.Dispose()
    $bitmap.Dispose()
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $resolved).Hash
Write-Output "Generated $resolved (640x360, SHA-256 $hash)"
