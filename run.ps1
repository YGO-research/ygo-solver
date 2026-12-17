# 在项目目录或其他工作目录执行。路径参数相对于调用者的当前工作目录。
if ($args.Count -eq 1 -and $args[0] -eq 'setup') {
    & (Join-Path $PSScriptRoot 'tools\setup.ps1')
    exit 0
}
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$target = Join-Path $PSScriptRoot 'target'
$tools = Join-Path $root 'build\step1\tools'
$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
$localCargo = Join-Path $tools 'cargo\bin\cargo.exe'
$names = @('Path','YGO_ROOT','YGO_CARDS_ONLY','CARGO_HOME','RUSTUP_HOME','RUST_MIN_STACK')
$before = @{}
foreach ($name in $names) { $before[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
try {
    if (!$env:YGO_ROOT) { $env:YGO_ROOT = Join-Path $root 'ygopro-core-rust\data' }
    $env:YGO_CARDS_ONLY = $null
    $env:RUST_MIN_STACK = '16777216'
    if (Test-Path -LiteralPath $localCargo) {
        $env:RUSTUP_HOME = Join-Path $tools 'rustup'
        $env:CARGO_HOME = Join-Path $tools 'cargo'
        $env:Path = "$(Split-Path -LiteralPath $localCargo);$env:Path"
        $cargo = $localCargo
    } else {
        $cargo = 'cargo.exe'
    }
    $common = @('--manifest-path',$manifest,'--target-dir',$target,'--locked','--release','--jobs','2')
    if ($args.Count -eq 0) { $args = @('demo') }
    switch ($args[0]) {
        'test'  { & $cargo test @common }
        'build' { & $cargo build @common }
        'deck-check' {
            $options = @($args | Select-Object -Skip 1)
            if ('--exe' -notin $options -and '--help' -notin $options) {
                & $cargo build @common
                if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            }
            & python -X utf8 -B (Join-Path $PSScriptRoot 'tools\check_decks.py') @options
        }
        'lint'  { & $cargo clippy @common --lib --bins --no-deps -- -D warnings }
        'memory' { & $cargo run @common --quiet --features allocation-meter -- bench }
        default { & $cargo run @common --quiet -- @args }
    }
    $code = $LASTEXITCODE
} finally {
    foreach ($name in $names) {
        # 原先没有定义的变量要真正移除，空字符串会让下一条命令从当前目录找卡库。
        if ($null -eq $before[$name]) {
            Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable($name,$before[$name],'Process')
        }
    }
}
exit $code
