$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$tracked = @(git -C $repoRoot ls-files)
if ($LASTEXITCODE -ne 0) {
    throw "无法读取 Git 跟踪文件"
}

$forbiddenPatterns = @(
    '^(docs/internal/|docs/working/|design/internal/|\.local/)',
    '(^|/)[^/]+\.internal\.md$',
    '(^|/)[^/]+\.private\.md$'
)

$violations = @(
    foreach ($path in $tracked) {
        $normalized = $path.Replace('\', '/')
        if ($forbiddenPatterns | Where-Object { $normalized -match $_ }) {
            $normalized
        }
    }
)

if ($violations.Count -gt 0) {
    Write-Error ("发现禁止公开的 Git 跟踪文件：" + [Environment]::NewLine + ($violations -join [Environment]::NewLine))
    exit 1
}

Write-Output "public-boundary-ok: $($tracked.Count) tracked files"
