# 仅在用户显式运行 setup 时联网。已存在的引擎和数据文件始终保留。
$repo = Split-Path -Parent $PSScriptRoot
$engine = Join-Path (Split-Path -Parent $repo) 'ygopro-core-rust'
$data = if ($env:YGO_ROOT) {
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:YGO_ROOT)
} else {
    Join-Path $engine 'data'
}
$cards = Join-Path $data 'external\BabelCDB'
$pins = Get-Content -Raw -Encoding utf8 -LiteralPath (Join-Path $PSScriptRoot 'sources.json') | ConvertFrom-Json -AsHashtable

function Get-YgoPinnedRepository($Source, [string]$Directory) {
    $revision = $Source.revision
    if (!(Test-Path -LiteralPath $Directory)) {
        Write-Host "Fetching $($Source.repository) @ $revision"
        git -c advice.detachedHead=false clone --quiet --depth=1 --no-tags --revision=$revision -c core.autocrlf=false "https://github.com/$($Source.repository).git" $Directory
        if ($LASTEXITCODE -ne 0) { throw "Clone failed. Check Git 2.49+ and network access." }
    }
    if (!(Test-Path -LiteralPath (Join-Path $Directory '.git'))) {
        throw "Expected a Git checkout at $Directory. Existing files were left untouched."
    }
    $head = git -C $Directory rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0 -or $head -ne $revision) {
        throw "Expected $revision at $Directory, found $head. Existing files were left untouched."
    }
}

Get-YgoPinnedRepository $pins.engine $engine
$expected = $pins.cards.sha256
if (Test-Path -LiteralPath $cards) {
    $extra = Get-ChildItem -LiteralPath $cards -File -Filter '*.cdb' -ErrorAction Stop |
        Where-Object { !$expected.Contains($_.Name) }
    if ($extra) {
        throw "Unexpected .cdb files in $cards. Keep this set intact and use a separate YGO_ROOT."
    }
}
$missing = foreach ($name in $expected.Keys) {
    $file = Join-Path $cards $name
    if (!(Test-Path -LiteralPath $file)) {
        $name
    } elseif ((Get-FileHash -LiteralPath $file -ErrorAction Stop).Hash -ne $expected[$name]) {
        throw "Unexpected card data at $file. No files were replaced. Check YGO_ROOT."
    }
}
if ($missing) {
    $revision = $pins.cards.revision
    Write-Host "Fetching $($pins.cards.repository) @ $revision"
    $url = "https://codeload.github.com/$($pins.cards.repository)/zip/$revision"
    $response = Invoke-WebRequest -Uri $url -TimeoutSec 120 -MaximumRetryCount 2 -ErrorAction Stop
    $zip = [IO.Compression.ZipArchive]::new($response.RawContentStream)
    try {
        # 只处理清单中的文件，全部校验通过后再写入。保留 Cargo 对 target 的管理。
        foreach ($name in $missing) {
            $entry = $zip.GetEntry("BabelCDB-$revision/$name")
            if (!$entry) { throw "Missing database in archive: $name" }
            $stream = $entry.Open()
            try {
                if ((Get-FileHash -InputStream $stream -ErrorAction Stop).Hash -ne $expected[$name]) {
                    throw "Card database checksum mismatch for $name."
                }
            } finally {
                $stream.Dispose()
            }
        }
        $null = [IO.Directory]::CreateDirectory($cards)
        foreach ($name in $missing) {
            $entry = $zip.GetEntry("BabelCDB-$revision/$name")
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $cards $name), $false)
        }
    } finally {
        $zip.Dispose()
    }
}
Write-Host "Engine $($pins.engine.revision) and $($expected.Count) card databases ready."
